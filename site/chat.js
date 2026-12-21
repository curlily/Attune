// The conversation. Each answer is a <section class="turn"> in the page; its
// question becomes a button in the dock, and asking it adds both to the end
// of the thread. `#free` in the address asks that one straight away.
(() => {
  const thread = document.getElementById("thread");
  const asks = document.getElementById("asks");
  const invited = document.documentElement.classList.contains("invited");
  const onWindows = /Windows/.test(navigator.userAgent);
  document.documentElement.classList.toggle("windows", onWindows);
  const still = matchMedia("(prefers-reduced-motion: reduce)");
  /** How long the cat thinks before it answers. */
  const THINKING_MS = 520;

  const make = (html) => {
    const template = document.createElement("template");
    template.innerHTML = html;
    return template.content.firstElementChild;
  };
  const cat = (pose) => `<svg class="attune-cat" aria-hidden="true"><use href="#cat-${pose}"/></svg>`;

  // The demos are one script, fetched the first time one is asked for.
  let demos;
  const show = (figure) => {
    demos ??= import("./demo.js");
    demos.then((d) => d.mount(figure, figure.dataset.demo)).catch(() => figure.remove());
  };

  /** Bring a turn into view; its heading takes focus, so a screen reader
   *  reads the answer and Tab carries on from there. */
  const look = (turn) => turn.scrollIntoView({ block: "start", behavior: still.matches ? "auto" : "smooth" });

  /** Add a turn to the end of the thread, with the question if there is one. */
  function say(turn) {
    if (!turn.hidden) return look(turn);
    const question = turn.dataset.ask;
    const answer = turn.querySelector(".answer");
    const face = turn.querySelector(".reply .attune-cat use");
    // Only the newest cat moves.
    for (const old of thread.querySelectorAll(".attune-cat.live")) old.classList.remove("live");
    face.parentElement.classList.add("live");
    thread.append(turn);
    turn.hidden = false;
    const heading = turn.querySelector("h2");
    const reply = () => {
      turn.classList.remove("thinking");
      face.setAttribute("href", "#cat-happy");
      answer.querySelectorAll("[data-demo]").forEach(show);
      heading.focus({ preventScroll: true });
      look(turn);
    };
    if (question && !still.matches) {
      turn.classList.add("thinking");
      face.setAttribute("href", "#cat-hurry");
      setTimeout(reply, THINKING_MS);
      look(turn);
    } else reply();
  }

  const buttons = new Map();
  function ask(turn) {
    buttons.get(turn)?.remove();
    if (!asks.children.length) {
      asks.append(make(`<a class="ask" href="https://github.com/curlily/Attune/issues">ask something else on GitHub</a>`));
    }
    say(turn);
  }

  for (const turn of document.querySelectorAll(".turn")) {
    // Dress the plain section as messages: yours, then Attune's.
    const answer = document.createElement("div");
    answer.className = "answer";
    answer.append(...turn.childNodes);
    answer.querySelector("h2").tabIndex = -1;
    const reply = make(`<div class="msg reply">${cat("happy")}<div><b>Attune</b><span class="dots" aria-hidden="true"><i></i><i></i><i></i></span></div></div>`);
    reply.lastElementChild.append(answer);
    const question = turn.dataset.ask;
    if (question) {
      const mine = make(`<div class="msg you"><svg class="me" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8Zm-7.5 8a7.5 7.5 0 0 1 15 0"/></svg><div><b>You</b><p></p></div></div>`);
      mine.querySelector("p").textContent = question;
      turn.append(mine);
    }
    turn.append(reply);
    turn.hidden = true;
    if (!question || ("invite" in turn.dataset && !invited)) continue;
    const button = make(`<button class="ask" type="button"></button>`);
    button.textContent = question;
    button.addEventListener("click", () => ask(turn));
    buttons.set(turn, button);
    asks.append(button);
  }

  const linked = () => {
    const turn = document.getElementById(location.hash.slice(1));
    if (turn && buttons.has(turn)) ask(turn);
  };
  addEventListener("hashchange", linked);
  linked();

  // An invite says this in its own message (join.js).
  const download = document.getElementById("download");
  download.addEventListener("click", (event) => {
    if (!onWindows) {
      event.preventDefault();
      return ask(document.getElementById("mac"));
    }
    const turn = document.getElementById("downloaded");
    // The link opens the releases page while the installer isn't known (download.js).
    turn.classList.toggle("manual", download.target === "_blank");
    say(turn);
  });

  const copy = document.getElementById("copy-page");
  copy.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(location.origin + location.pathname);
      copy.textContent = "Copied";
    } catch {
      copy.textContent = "Copy it from the address bar";
    }
    setTimeout(() => (copy.textContent = "Copy link for your PC"), 2000);
  });
})();
