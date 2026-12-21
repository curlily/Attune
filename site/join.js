// A link to this page with ?join=<code> is an invite, from Attune's Invite
// button or a Listen along button on someone's Discord status. &by=<name>
// says who sent it, when the link knows. The page opens
// attune://join/<code>, which starts Attune (or reaches the copy already
// running) and joins. A browser can't tell whether Attune is installed, so
// the page stays up and says what to do next.
(() => {
  const root = document.documentElement;
  // Same rules as normalize_join_code in protocol/src/messages.rs.
  const query = new URLSearchParams(location.search);
  const code = (query.get("join") ?? "").trim().toUpperCase();
  if (!/^[A-HJ-NP-Z]{4}$/.test(code)) return root.classList.remove("invited");
  root.classList.add("invited");

  // Anyone can edit a link, so the name is only ever shown as plain text: one
  // line, no invisible characters, and no longer than a name in Attune
  // (MAX_DISPLAY_NAME_CHARS).
  const name = [...(query.get("by") ?? "").replace(/\p{C}|\p{Zl}|\p{Zp}/gu, "").replace(/\s+/g, " ").trim()]
    .slice(0, 32)
    .join("");

  const $ = (id) => document.getElementById(id);
  const link = `attune://join/${code}`;
  const get = $("invite-get");
  const open = $("invite-open");
  const copy = $("invite-copy");
  document.title = name ? `${name} invited you · Attune` : `Join ${code} · Attune`;
  if (name) $("invite-title").textContent = `${name} wants to listen with you.`;
  $("invite-code").append(...[...code].map((letter) => Object.assign(document.createElement("span"), { textContent: letter })));
  $("invite-code").setAttribute("aria-label", `Code ${[...code].join(" ")}`);
  open.href = link;

  const WHAT = "Everyone stays in their own music app. Attune keeps you all on the same song, at the same moment.";
  /** What the message says and offers in each state. `main` is the filled button. */
  const STATES = {
    opening: { pose: "hurry", title: "Opening Attune…", text: "Your browser may ask first.", main: open },
    opened: { pose: "happy", title: "Over to Attune.", text: "Close this page once you're in. If nothing opened, you may not have Attune yet.", main: open, also: get },
    missing: { pose: "rest", title: "Don't have Attune yet?", text: WHAT, main: get, also: open },
    downloaded: {
      pose: "happy",
      title: "Run the installer, then come back here.",
      text: "Windows may say “Windows protected your PC”, because I'm one developer without a paid certificate. Choose More info, then Run anyway.",
      main: open,
    },
    // The releases page opened instead of the installer (download.js).
    picking: {
      pose: "happy",
      title: "Pick the file ending in -setup.exe.",
      text: "Run it, then come back here. If Windows says “Windows protected your PC”, choose More info, then Run anyway.",
      main: open,
    },
    elsewhere: { pose: "rest", title: "Open this on your Windows PC.", text: "Attune doesn't run on this device. Send yourself the link, or type the code into Attune.", main: copy },
  };
  let state;
  function go(next) {
    state = next;
    const { pose, title, text, main, also } = STATES[next];
    $("invite-cat").firstElementChild.setAttribute("href", `#cat-${pose}`);
    $("invite-state").textContent = title;
    $("invite-text").textContent = text;
    for (const button of [get, open, copy]) {
      button.hidden = button !== main && button !== also;
      button.classList.toggle("quiet", button !== main);
    }
  }

  let timer;
  function tryOpening() {
    go("opening");
    // Chromium browsers (Chrome, Edge, Opera) quietly ignore a link nothing
    // handles. Firefox would replace this page with an error, so there the
    // link opens in a hidden frame: it still asks to open Attune, and an
    // error stays inside the frame. (Chromium won't open apps from frames.)
    if (navigator.userAgentData) {
      location.href = link;
    } else {
      const frame = document.createElement("iframe");
      frame.hidden = true;
      frame.src = link;
      document.body.append(frame);
      setTimeout(() => frame.remove(), 10_000);
    }
    clearTimeout(timer);
    timer = setTimeout(() => state === "opening" && go("missing"), 2500);
  }

  // The page loses focus when the browser asks to open Attune, or Attune
  // comes to the front.
  const leaving = () => state === "opening" && go("opened");
  window.addEventListener("blur", leaving);
  document.addEventListener("visibilitychange", () => document.hidden && leaving());

  open.addEventListener("click", (event) => {
    event.preventDefault();
    tryOpening();
  });
  get.addEventListener("click", () => go(get.target === "_blank" ? "picking" : "downloaded"));
  let copied;
  copy.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(location.href);
      copy.textContent = "Copied";
    } catch {
      copy.textContent = "Copy it from the address bar";
    }
    clearTimeout(copied);
    copied = setTimeout(() => (copy.textContent = "Copy link"), 2000);
  });

  if (/Windows/.test(navigator.userAgent)) {
    go("opening");
    // Leaving for attune:// mid-load can cut off the rest of the page.
    if (document.readyState === "complete") tryOpening();
    else window.addEventListener("load", tryOpening, { once: true });
  } else {
    go("elsewhere");
  }
})();
