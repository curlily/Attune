// App-wide state. Rust is the source of truth: this mirrors what commands
// return and what events report, and the screens render from it.

import { LogicalSize, getCurrentWindow } from "@tauri-apps/api/window";
import {
  api,
  errorText,
  events,
  type Notice,
  type ProviderAvailability,
  type ProviderId,
  type RuntimeStatus,
  type Settings,
} from "./api";
import { saveTheme, savedTheme, systemMode, watchSystemMode, type Mode, type ThemeChoice } from "./theme";

export type Screen = "loading" | "firstRun" | "connect" | "lobby" | "jam";
export type Tone = "info" | "success" | "warning" | "error";

export interface Toast {
  id: number;
  text: string;
  tone: Tone;
  /** A button on the message, e.g. "Step out". */
  action?: { label: string; run: () => void };
}

/** Opens Attune and joins, or offers the download (site/join.js). */
const JOIN_PAGE = "https://curlily.github.io/Attune/?join=";

const TOAST_MS = 5000;
/** The window can be any size from these up (page px; tauri.conf.json
 *  starts it at 360 × 560). Only a session goes shorter, into the tiny view. */
export const MIN_WIDTH = 360;
export const MIN_HEIGHT = 440;
/** The tiny view's size. */
export const TINY_WIDTH = 380;
export const TINY_HEIGHT = 96;
/** Below this the session shows only the tiny view. */
const TINY_BELOW = 190;

/**
 * The window size that holds `width` x `height` page pixels. Windows' Text
 * size setting (Accessibility) makes WebView2 draw the whole page bigger
 * without growing the window, so one page pixel can be more than one
 * logical pixel; sized in logical pixels the page overflowed and wrapped.
 * The page's devicePixelRatio carries the display scale and the text
 * scale; the window's scale factor only the display's. Either way round:
 * checked with WebView2 forced to 1.0 and to 1.5 on a 1.25 display, the
 * page got its 380 px both times.
 */
export async function windowSize(width: number, height: number): Promise<LogicalSize> {
  const display = await getCurrentWindow()
    .scaleFactor()
    .catch(() => window.devicePixelRatio);
  const text = Math.min(3, Math.max(0.5, window.devicePixelRatio / display));
  return new LogicalSize(Math.round(width * text), Math.round(height * text));
}

/**
 * The window's invisible resize borders, in logical pixels. On Windows a
 * frameless window with a shadow keeps them around its page, and tao sizes
 * the page right (it adds them) but applies min/max sizes to the window
 * *with* them. Limits of 380 page px let the whole window be 380 wide, so
 * the first drag of an edge snapped the page narrower by the borders. Sent
 * with the limits, they make min and max the page's size again.
 */
async function resizeBorders(): Promise<{ width: number; height: number }> {
  if (!navigator.userAgent.includes("Windows")) return { width: 0, height: 0 };
  const win = getCurrentWindow();
  const [outer, inner, scale] = await Promise.all([win.outerSize(), win.innerSize(), win.scaleFactor()]);
  return {
    width: Math.max(0, outer.width - inner.width) / scale,
    height: Math.max(0, outer.height - inner.height) / scale,
  };
}

export const PROVIDER_NAMES: Record<string, string> = {
  Tidal: "TIDAL",
  Spotify: "Spotify",
  YoutubeMusic: "YouTube Music",
  AppleMusic: "Apple Music",
  SoundCloud: "SoundCloud",
  Cider: "Cider",
  Limusic: "Limusic",
  tidal: "TIDAL",
  spotify: "Spotify",
  "youtube-music": "YouTube Music",
  "apple-music": "Apple Music",
  soundcloud: "SoundCloud",
  cider: "Cider",
  limusic: "Limusic",
};

class App {
  loaded = $state(false);
  settings = $state<Settings | null>(null);
  providers = $state<ProviderAvailability[]>([]);
  connected = $state<ProviderId | null>(null);
  /** Attune is connecting to this one by itself (the last one, on start). */
  autoConnecting = $state<ProviderId | null>(null);
  status = $state<RuntimeStatus | null>(null);
  code = $state<string | null>(null);
  rejoinCode = $state<string | null>(null);
  toasts = $state<Toast[]>([]);
  /** Why the music app stepped out by itself ("advertisement", "preview"),
   *  while it's out; null when the user stepped out. */
  interruption = $state<string | null>(null);
  /** The music apps couldn't be looked up, in words. */
  providersError = $state<string | null>(null);
  /** "Leave" was pressed once and asks again. */
  confirmLeave = $state(false);
  #showSettings = $state(false);
  /** Which settings page is open: the list, or one of its sub-pages. */
  settingsPage = $state<"main" | "overlay">("main");
  get showSettings() {
    return this.#showSettings;
  }
  /** Closing Settings goes back to its first page for next time. */
  set showSettings(shown: boolean) {
    this.#showSettings = shown;
    if (!shown) this.settingsPage = "main";
  }
  /** "Change" in the lobby: choosing another music app while one is connected. */
  choosingProvider = $state(false);
  /** The window's height; a short one shows the session as the tiny view. */
  height = $state(window.innerHeight);
  /** The window's size before its last resize. */
  sizeBefore: [number, number] = [window.innerWidth, window.innerHeight];
  pinned = $state(false);
  /** "auto" takes the connected music app's colour. */
  theme = $state<ThemeChoice>(savedTheme());
  /** Light or dark, following the system (always dark on Linux). */
  mode = $state<Mode>(systemMode());
  /** Take songs someone in the session can't play out of the queue. */
  autoRemove = $state(readFlag("attune.autoRemove"));
  /** Join code from a attune:// link, joined as soon as the lobby can. */
  linkCode = $state<string | null>(null);
  /** Bumped each time the window is shown, to replay the opening animation. */
  shown = $state(0);

  #nextToast = 1;
  /** Counts status events, so a slower command result can't undo a newer one. */
  #statusEvents = 0;
  /** Size to go back to from the tiny view. */
  #sizeBeforeTiny: [number, number] | null = null;
  /** Entries already asked to be removed, so each is asked for once. */
  #removing = new Set<string>();

  screen: Screen = $derived.by(() => {
    if (!this.loaded) return "loading";
    if (!this.settings?.displayName) return "firstRun";
    if (this.status && this.status.sync !== "ended") return "jam";
    if (!this.connected || this.choosingProvider) return "connect";
    return "lobby";
  });

  /** Whether you host the session you're in. */
  get isHost(): boolean {
    return !!this.status && this.status.hostClientId === this.status.clientId;
  }

  /** Whether your music app's autoplay is the one that adds songs: you host, or nobody does. */
  get autoplayCounts(): boolean {
    return !this.status || this.status.hostClientId === null || this.isHost;
  }

  /** The host's display name, if known. */
  get hostName(): string | null {
    const host = this.status?.hostClientId;
    return this.status?.participants.find((p) => p.clientId === host)?.displayName ?? null;
  }

  /** Whether you may change what's playing in the session you're in. */
  get canControl(): boolean {
    return !this.status || this.status.othersCanControl || this.isHost;
  }

  /** Why a control is unavailable, for its tooltip; null when it isn't. */
  get lockedReason(): string | null {
    return this.canControl ? null : `Only ${this.hostName ?? "the host"} can change what's playing`;
  }

  get providerName(): string {
    return this.connected ? PROVIDER_NAMES[this.connected] : "your music app";
  }

  /** The session in its smallest form: song, listeners' dots, a few buttons. */
  get tiny(): boolean {
    return this.screen === "jam" && this.height < TINY_BELOW;
  }

  async init() {
    this.height = window.innerHeight;
    this.mode = systemMode();
    watchSystemMode((mode) => (this.mode = mode));
    let size: [number, number] = [window.innerWidth, window.innerHeight];
    window.addEventListener("resize", () => {
      this.sizeBefore = size;
      size = [window.innerWidth, window.innerHeight];
      this.height = window.innerHeight;
    });
    await Promise.all([
      events.onStatus((status) => this.#onStatus(status)),
      events.onNotice((notice) => this.#onNotice(notice)),
      events.onProviderChanged((id) => {
        this.connected = id;
        this.autoConnecting = null;
      }),
      events.onJoinLink((code) => this.#onJoinLink(code)),
      events.onProviderLost((name) => {
        this.connected = null;
        this.choosingProvider = false;
        this.showSettings = false;
        this.toast(`Lost the connection to ${name}. Connect again to keep listening.`, "warning");
        void this.refreshProviders();
        void this.refreshRejoin();
      }),
      events.onWindowShown(() => {
        this.shown++;
      }),
    ]);
    // The rejoin offer asks the server whether that session still runs:
    // it shows up when the answer comes, not holding up the window.
    void this.refreshRejoin();
    const [settings, overview, status] = await Promise.all([
      api.getSettings(),
      api.getProviders(),
      api.getSessionStatus(),
    ]);
    this.settings = settings;
    this.providers = overview.providers;
    this.connected = overview.connected;
    this.autoConnecting = overview.connected ? null : overview.connecting;
    this.status = status;
    if (status) this.code = await api.getJoinCode().catch(() => null);
    this.loaded = true;
    const link = await api.takeJoinLink().catch(() => null);
    if (link) this.#onJoinLink(link);
  }

  setAutoRemove(on: boolean) {
    this.autoRemove = on;
    writeFlag("attune.autoRemove", on);
    this.#removeUnplayable();
  }

  /**
   * With auto-remove on, take out every queued song someone can't play.
   * Others with it on may ask too; a song already gone is no error.
   */
  #removeUnplayable() {
    if (!this.autoRemove || !this.status || !this.canControl) return;
    for (const warning of this.status.warnings) {
      if (!warning.missingFor.length || this.#removing.has(warning.entryId)) continue;
      this.#removing.add(warning.entryId);
      api.queueRemove(warning.entryId).catch(() => this.#removing.delete(warning.entryId));
    }
  }

  setTheme(theme: ThemeChoice) {
    this.theme = theme;
    saveTheme(theme);
  }

  async setPinned(pinned: boolean) {
    this.pinned = pinned;
    await api.setPinned(pinned).catch((error) => this.toast(errorText(error), "error"));
  }

  #onJoinLink(code: string) {
    if (this.screen === "jam") {
      if (this.code !== code) this.toast(`Leave this session first to join ${code}.`, "warning");
      return;
    }
    this.linkCode = code;
    if (this.screen !== "lobby") {
      this.toast(`Attune joins ${code} once your music app is connected.`, "info");
    }
  }

  async refreshProviders() {
    try {
      const overview = await api.getProviders();
      this.providers = overview.providers;
      this.connected = overview.connected;
      this.autoConnecting = overview.connected ? null : overview.connecting;
      this.providersError = null;
    } catch (error) {
      // Asked again every few seconds: shown in place, not as a message.
      this.providersError = errorText(error);
    }
  }

  async refreshRejoin() {
    const code = await api.getRejoinOffer().catch(() => null);
    // Joined meanwhile: nothing to offer.
    this.rejoinCode = this.status ? null : code;
  }

  /** Run a create/join and adopt its result. Throws for the caller to show. */
  async enter(start: () => Promise<{ code: string; status: RuntimeStatus }>) {
    const before = this.#statusEvents;
    const info = await start();
    this.code = info.code;
    // Events can arrive before the command's reply; theirs is newer.
    if (this.#statusEvents === before) this.status = info.status;
    this.rejoinCode = null;
  }

  async leave() {
    try {
      await api.leaveSession();
    } catch (error) {
      this.toast(errorText(error), "error");
    }
    this.status = null;
    this.code = null;
    await this.leaveTiny();
  }

  /** The button that just copied something (`at`): it says so itself. */
  copied = $state<string | null>(null);
  #copiedTimer: ReturnType<typeof setTimeout> | undefined;

  async copyCode(at: string) {
    await this.#copy(this.code, at);
  }

  async copyLink(at: string) {
    // The page says who sent the invite (site/join.js).
    const name = this.settings?.displayName;
    const by = name ? `&by=${encodeURIComponent(name)}` : "";
    await this.#copy(this.code && JOIN_PAGE + this.code + by, at);
  }

  async #copy(text: string | null, at: string) {
    if (!text) return;
    try {
      await navigator.clipboard.writeText(text);
      this.copied = at;
      clearTimeout(this.#copiedTimer);
      this.#copiedTimer = setTimeout(() => (this.copied = null), 1600);
    } catch {
      this.toast("Copying didn't work. Try again.", "error");
    }
  }

  /** Follow the session again. */
  async resync() {
    await api.resync().catch((error) => this.toast(errorText(error), "error"));
  }

  async stepOut() {
    this.interruption = null;
    await api.stepOut().catch((error) => this.toast(errorText(error), "error"));
  }

  #confirmTimer: ReturnType<typeof setTimeout> | undefined;
  #confirmSince = 0;

  /**
   * Leaving takes two presses. Returns whether this one counts: the second,
   * unless it came so fast that it's the other half of a double-click.
   */
  pressLeave(): boolean {
    clearTimeout(this.#confirmTimer);
    if (this.confirmLeave && Date.now() - this.#confirmSince > 400) {
      this.confirmLeave = false;
      return true;
    }
    if (!this.confirmLeave) this.#confirmSince = Date.now();
    this.confirmLeave = true;
    this.#confirmTimer = setTimeout(() => (this.confirmLeave = false), 3000);
    return false;
  }

  toast(text: string, tone: Tone = "info", action?: Toast["action"]) {
    const id = this.#nextToast++;
    this.toasts = [...this.toasts, { id, text, tone, action }].slice(-3);
    // One with a button stays a little longer, to be pressed.
    setTimeout(() => this.dismissToast(id), action ? TOAST_MS * 2 : TOAST_MS);
  }

  dismissToast(id: number) {
    this.toasts = this.toasts.filter((toast) => toast.id !== id);
  }

  /** Snap to the tiny view, or back to the size it had before. */
  async toggleTiny() {
    if (this.tiny) {
      await this.leaveTiny();
    } else {
      this.#sizeBeforeTiny = [window.innerWidth, window.innerHeight];
      await this.setSize(TINY_WIDTH, TINY_HEIGHT);
    }
  }

  /** Out of the tiny view (or a window too short for the screen it shows):
   *  back to the size from before, or at least the smallest full one. */
  async leaveTiny() {
    const [width, height] = this.#sizeBeforeTiny ?? [window.innerWidth, window.innerHeight];
    this.#sizeBeforeTiny = null;
    const unchanged = width === window.innerWidth && height === window.innerHeight;
    if (unchanged && width >= MIN_WIDTH && height >= MIN_HEIGHT) return;
    await this.setSize(Math.max(MIN_WIDTH, width), Math.max(MIN_HEIGHT, height));
  }

  /**
   * Resize to `width` x `height` page px. Never read a size back from the
   * page early in start-up: the web view can report a much smaller one, and
   * sending that back once locked a friend's window at a sliver.
   */
  async setSize(width: number, height: number) {
    try {
      await getCurrentWindow().setSize(await windowSize(Math.round(width), Math.round(height)));
    } catch (error) {
      this.toast(errorText(error), "error");
    }
  }

  /**
   * The smallest the window can be dragged to: shorter in a session, which
   * has the tiny view. tauri.conf.json's limits leave out the resize
   * borders (see `resizeBorders`), so they're set from here.
   */
  async applyLimits(inSession: boolean) {
    try {
      const win = getCurrentWindow();
      const borders = await resizeBorders();
      const size = await windowSize(MIN_WIDTH, inSession ? TINY_HEIGHT : MIN_HEIGHT);
      await win.setMinSize(new LogicalSize(size.width + borders.width, size.height + borders.height));
      await win.setMaxSize(null);
    } catch {
      // The limits stay as they were; nothing the user can do about it.
    }
  }

  #onStatus(status: RuntimeStatus) {
    this.#statusEvents++;
    if (status.sync === "ended") {
      // The session is over for us; back to the lobby.
      this.status = null;
      this.code = null;
      void this.leaveTiny();
      void this.refreshRejoin();
      return;
    }
    // Back from an ad or preview: its reason is over.
    if (this.status?.sync === "steppedOut" && status.sync !== "steppedOut") this.interruption = null;
    this.status = status;
    this.#removeUnplayable();
  }

  #onNotice(notice: Notice) {
    const provider = this.providerName;
    switch (notice.kind) {
      case "interrupted":
        // The session view says it for as long as it lasts.
        this.interruption = notice.reason;
        break;
      case "notAllowed":
        this.toast(`Undone: only ${notice.host} controls playback`, "warning", {
          label: "Step out",
          run: () => void this.stepOut(),
        });
        break;
      case "queueEditUndone":
        this.toast("Undone: the queue had just changed", "warning");
        break;
      case "songUnavailable":
        this.toast(`“${notice.title}” isn't on ${provider}`, "warning");
        break;
      case "resynced":
        this.toast("Back in sync", "success");
        break;
      case "desynchronized":
        // The session view says so, with what to do, while it lasts.
        break;
      case "serverError":
        this.toast("The server had a problem", "error");
        break;
      case "ended":
        this.toast(
          notice.reason === "left"
            ? "You left the session"
            : notice.reason === "removed"
              ? "You were removed from the session"
              : "The session has ended",
          "info",
        );
        break;
    }
  }
}

function readFlag(key: string): boolean {
  try {
    return localStorage.getItem(key) === "1";
  } catch {
    return false;
  }
}

function writeFlag(key: string, on: boolean) {
  try {
    localStorage.setItem(key, on ? "1" : "0");
  } catch {
    // Applies until Attune restarts.
  }
}

export const app = new App();
