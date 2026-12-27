// Typed access to the Rust side: commands (invoke) and events (listen).
// The types mirror the Rust structs' JSON (camelCase).

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export type ProviderId =
  | "Tidal"
  | "Spotify"
  | "YoutubeMusic"
  | "AppleMusic"
  | "SoundCloud"
  | "Cider"
  | "Limusic";

export interface ProviderAvailability {
  id: ProviderId;
  displayName: string;
  installed: boolean;
  running: boolean;
  /** Running with Attune's debug port: connecting won't restart it. */
  ready: boolean;
  unsupported: string | null;
  /** A website Attune opens in a browser window of its own. */
  inBrowser: boolean;
  /** The browser that window opens in ("Edge"). */
  browser: string | null;
  /** A one-time pairing has been done (Limusic device link). */
  paired: boolean;
}

export interface ProviderOverview {
  providers: ProviderAvailability[];
  connected: ProviderId | null;
  /** Being connected right now, e.g. the last one when Attune starts. */
  connecting: ProviderId | null;
}

export interface Settings {
  displayName: string | null;
  serverUrl: string;
  lastProvider: ProviderId | null;
  /** When Windows starts Attune, start and connect the last music app too. */
  startMusicApp: boolean;
  listeningOffsetMs: number;
  clientId: string;
  skippedUpdateVersion: string | null;
  /** Show the session's song on your Discord profile. */
  discordPresence: boolean;
  /** A "Listen along" button on the Discord status that shares the join code. */
  discordListenAlong: boolean;
  /** Let others change what's playing (counts while you host). */
  othersCanControl: boolean;
  overlay: OverlaySettings;
}

export type Corner = "topLeft" | "topRight" | "bottomLeft" | "bottomRight";
/** fullScreen: only over a full-screen app or game; hidden: also whenever
 *  Attune's window is in the tray or minimised; always: everywhere,
 *  Attune included. */
export type ShowWhen = "fullScreen" | "hidden" | "always";

/** The small notification drawn over other apps and games. */
export interface OverlaySettings {
  enabled: boolean;
  /** flash: shown for a moment when something happens; persistent: always
   *  there in a session, showing the song between events. */
  mode: OverlayMode;
  corner: Corner;
  /** How long a notification stays up (1000 to 5000). */
  flashMs: number;
  showWhen: ShowWhen;
  /** Paused, skipped, queue changes and the like by others. */
  playback: boolean;
  /** Joined, left, new host. */
  people: boolean;
  /** Catching up, stepped out, out of sync. */
  sync: boolean;
  /** Flash mode: the new song's name and cover when the song changes. */
  songs: boolean;
  /** Persistent mode: the song shows faded while nothing else is up. */
  dimIdle: boolean;
}

export type OverlayMode = "flash" | "persistent";

export interface UpdateInfo {
  version: string;
  currentVersion: string;
  /** Release notes, if the release has any. */
  notes: string | null;
}

export interface UpdateProgress {
  downloaded: number;
  total: number | null;
}

export interface SettingsUpdate {
  displayName?: string;
  serverUrl?: string;
  listeningOffsetMs?: number;
  discordPresence?: boolean;
  discordListenAlong?: boolean;
  othersCanControl?: boolean;
  startMusicApp?: boolean;
  /** Replaces the overlay settings as a whole. */
  overlay?: OverlaySettings;
}

export type SyncState =
  | "resyncing"
  | "synced"
  | "waitingForNextSong"
  | "steppedOut"
  | "error"
  | "reconnecting"
  | "ended";

export type ParticipantStatus =
  | "synced"
  | "resyncing"
  | "waitingForNextSong"
  | "detached"
  | "error";

export interface Participant {
  clientId: string;
  displayName: string;
  provider?: string;
  status: ParticipantStatus;
  connected: boolean;
  unavailableEntryIds: string[];
}

export interface Track {
  title: string;
  artists: string[];
  isrc?: string;
  album?: string;
  durationMs?: number;
  /** Album art from the provider that queued the song. */
  coverUrl?: string;
  /** The service that queued the song, and its ID there. */
  provider?: string;
  providerTrackId?: string;
}

export interface QueueItem {
  entryId: string;
  track: Track;
  /** Display name of who queued it. */
  addedBy?: string | null;
  playableHere: boolean;
}

export interface Playback {
  isPlaying: boolean;
  positionMs: number;
  /** On this computer's clock. */
  positionCapturedAtMs: number;
}

export interface UnavailableWarning {
  entryId: string;
  title: string;
  artists: string[];
  songsAhead: number;
  missingFor: string[];
}

export interface RuntimeStatus {
  sessionId: string;
  clientId: string;
  sync: SyncState;
  /** While synced: how far the music app is behind (negative: ahead), once
   *  that lasted a few seconds. null when it plays in step. */
  behindMs: number | null;
  sequence: number;
  queue: QueueItem[];
  playback: Playback;
  participants: Participant[];
  warnings: UnavailableWarning[];
  /** Who hosts the session; null on servers that predate hosts. */
  hostClientId: string | null;
  /** Whether you can remove others from the session. */
  canRemove: boolean;
  /** Whether people other than the host may change what's playing. */
  othersCanControl: boolean;
  /** What happens when the current song ends. */
  repeat: RepeatMode;
  /** Whether your music app has autoplay on. Only the host's adds songs. */
  autoplay: boolean;
}

export type RepeatMode = "off" | "one";

export interface SessionInfo {
  code: string;
  status: RuntimeStatus;
}

export type Notice =
  | { kind: "queueEditUndone" }
  | { kind: "notAllowed"; host: string }
  | { kind: "interrupted"; reason: string }
  | { kind: "songUnavailable"; title: string }
  | { kind: "resynced" }
  | { kind: "desynchronized"; message: string }
  | { kind: "serverError"; message: string }
  | { kind: "ended"; reason: string };

interface PlayState {
  track: { cover_url: string | null } | null;
}

/** A message for the user from a rejected command. Rust words them (see
 *  src-tauri/src/error.rs); anything else is a fault in this page. */
export function errorText(error: unknown): string {
  return typeof error === "string" ? error : "Something went wrong. Try again.";
}

export const api = {
  getSettings: () => invoke<Settings>("get_settings"),
  updateSettings: (update: SettingsUpdate) => invoke<Settings>("update_settings", { update }),

  getProviders: () => invoke<ProviderOverview>("get_providers"),
  connectProvider: (id: ProviderId, code?: string) =>
    invoke<void>("connect_provider", { id, code: code ?? null }),
  disconnectProvider: () => invoke<void>("disconnect_provider"),
  /** Cover art of what the connected app is playing, if it has one. */
  coverUrl: async () => (await invoke<PlayState>("get_playstate")).track?.cover_url ?? null,

  createSession: () => invoke<SessionInfo>("create_session"),
  joinSession: (code: string) => invoke<SessionInfo>("join_session", { code }),
  getRejoinOffer: () => invoke<string | null>("get_rejoin_offer"),
  rejoinSession: () => invoke<SessionInfo>("rejoin_session"),
  dismissRejoin: () => invoke<void>("dismiss_rejoin"),
  leaveSession: () => invoke<void>("leave_session"),
  removeParticipant: (clientId: string) => invoke<void>("remove_participant", { clientId }),
  stepOut: () => invoke<void>("step_out"),
  resync: () => invoke<void>("resync"),
  queueMove: (entryId: string, toIndex: number) => invoke<void>("queue_move", { entryId, toIndex }),
  queueRemove: (entryId: string) => invoke<void>("queue_remove", { entryId }),
  setRepeat: (mode: RepeatMode) => invoke<void>("set_repeat", { mode }),
  setAutoplay: (enabled: boolean) => invoke<void>("set_autoplay", { enabled }),
  /** Play a queued song now, in place of the current one. */
  queuePlayNow: (entryId: string) => invoke<void>("queue_play_now", { entryId }),
  getSessionStatus: () => invoke<RuntimeStatus | null>("get_session_status"),
  getJoinCode: () => invoke<string>("get_join_code"),

  setPinned: (pinned: boolean) => invoke<void>("set_window_pinned", { pinned }),
  hideWindow: () => invoke<void>("hide_window"),
  /** A join code from an attune:// link not handled yet. */
  takeJoinLink: () => invoke<string | null>("take_join_link"),
  getAutostart: () => invoke<boolean>("get_autostart"),

  /** A newer release, if there is one. `automatic`: the quiet check on launch. */
  checkForUpdate: (automatic: boolean) => invoke<UpdateInfo | null>("check_for_update", { automatic }),
  /** Download and install what the last check found, then restart. */
  installUpdate: () => invoke<void>("install_update"),
  skipUpdate: (version: string) => invoke<void>("skip_update", { version }),
  setAutostart: (enabled: boolean) => invoke<boolean>("set_autostart", { enabled }),
  /** Save this run's log to Downloads and show it; returns the file's path. */
  saveLog: () => invoke<string>("save_log"),
  /** Show a sample notification on the overlay, whatever is in front. */
  testOverlay: () => invoke<void>("test_overlay"),
  /** Open the licences of the software Attune is built with. */
  openNotices: () => invoke<void>("open_notices"),
  /** Open a website in the user's browser. */
  openUrl: (url: string) => invoke<void>("plugin:opener|open_url", { url }),
};

export const events = {
  onStatus: (handler: (status: RuntimeStatus) => void): Promise<UnlistenFn> =>
    listen<RuntimeStatus>("session-status-changed", (event) => handler(event.payload)),
  onNotice: (handler: (notice: Notice) => void): Promise<UnlistenFn> =>
    listen<Notice>("session-notice", (event) => handler(event.payload)),
  onProviderChanged: (handler: (id: ProviderId | null) => void): Promise<UnlistenFn> =>
    listen<ProviderId | null>("provider-changed", (event) => handler(event.payload)),
  /** The music app went away on its own (closed, or reopened normally). */
  onProviderLost: (handler: (name: string) => void): Promise<UnlistenFn> =>
    listen<string>("provider-lost", (event) => handler(event.payload)),
  onJoinLink: (handler: (code: string) => void): Promise<UnlistenFn> =>
    listen<string>("join-link", (event) => handler(event.payload)),
  onUpdateProgress: (handler: (progress: UpdateProgress) => void): Promise<UnlistenFn> =>
    listen<UpdateProgress>("update-progress", (event) => handler(event.payload)),
  onWindowShown: (handler: () => void): Promise<UnlistenFn> =>
    listen("window-shown", () => handler()),
  /** While joining: the session exists; its songs are being found now. */
  onJoinFound: (handler: () => void): Promise<UnlistenFn> => listen("join-found", () => handler()),
};
