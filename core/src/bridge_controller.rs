use std::{
    ffi::OsStr,
    path::Path,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use chromiumoxide::cdp::{
    browser_protocol::{
        emulation::SetFocusEmulationEnabledParams,
        log::{EnableParams as LogEnableParams, EventEntryAdded},
        page::{
            DialogType, EnableParams as PageEnableParams, EventFrameStartedLoading,
            EventJavascriptDialogOpening, HandleJavaScriptDialogParams, ReloadParams,
        },
    },
    js_protocol::runtime::{
        AddBindingParams, EnableParams as RuntimeEnableParams, EvaluateParams, EventBindingCalled,
        EventConsoleApiCalled, EventExceptionThrown, StackTrace,
    },
};
use chromiumoxide::{Browser, Page, cdp::browser_protocol::target::SetAutoAttachParams};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sysinfo::System;
use tokio::sync::broadcast;
use tokio::time::{sleep, timeout};
use tracing::{debug, error, info, warn};

use crate::{
    Error, Result, ports,
    protocol::{QueueEntry, SessionMusicState, SessionOperation, SessionSnapshot, TrackDescriptor},
    structs::{BrowserPage, PlayState, ProviderConfig, QueueState, Track},
};

/// Attach a static context to a chromiumoxide failure.
fn cdp(context: &'static str) -> impl FnOnce(chromiumoxide::error::CdpError) -> Error {
    move |source| Error::Cdp { context, source }
}

/// Result of applying session state or an operation to the provider.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyOutcome {
    /// Upcoming entries the provider could not find. They were left out of the
    /// provider's queue but remain in the session.
    pub unavailable_entry_ids: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum BridgeEvent {
    Ready,
    PlaystateChange(PlayState),
    QueueChange(QueueState),
    Operation(SessionOperation),
    /// The provider can't follow the session for a while, or can again.
    Interruption(Interruption),
    /// The music app's autoplay setting changed during a session (the
    /// user's doing: Attune never changes it).
    Autoplay(AutoplayChange),
    /// The music app's own autoplay played a song of its own after the
    /// session's last one. The adapter paused it and reported nothing else.
    OwnAutoplay,
    Error(String),
    /// Attune lost the music client: it was closed, or restarted without the
    /// debug port. Sent once; every later call fails with
    /// [`Error::ProviderClosed`]. Never sent by the page.
    #[serde(skip)]
    Closed,
}

/// Something outside the user's control took over playback, e.g. an
/// advertisement. The session goes on without this client meanwhile.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Interruption {
    pub active: bool,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct AutoplayChange {
    pub enabled: bool,
}

pub struct BridgeController {
    config: ProviderConfig,
    browser: Option<Browser>,
    page: Option<Page>,
    event_tx: broadcast::Sender<BridgeEvent>,
    handler_task: Option<tokio::task::JoinHandle<()>>,
    event_task: Option<tokio::task::JoinHandle<()>>,
    /// Set once the music client is gone; see [`BridgeEvent::Closed`].
    closed: Arc<AtomicBool>,
    watch_task: Option<tokio::task::JoinHandle<()>>,
}

/// Ready normally arrives within a second of the reload; the first attempt
/// gives up early so the retry in [`BridgeController::initialise`] can start.
const FIRST_READY_TIMEOUT: Duration = Duration::from_secs(10);
const READY_TIMEOUT: Duration = Duration::from_secs(30);
/// A reload that hasn't started navigating by then is retried from the page.
const RELOAD_FALLBACK_AFTER: Duration = Duration::from_secs(2);
/// How often the connected client's debug port is checked.
const WATCH_INTERVAL: Duration = Duration::from_secs(2);
/// Failed checks in a row before the client counts as gone. The port stays
/// open through the page's own reloads, so one miss is already unusual.
const WATCH_MISSES: u32 = 2;
/// How long a browser that runs without the provider's page gets to bring it
/// back (e.g. mid-reload) before the page is opened again.
const PAGE_RETURN_TIMEOUT: Duration = Duration::from_secs(3);
/// How long the page may take over `ProviderConfig::before_reload`.
const BEFORE_RELOAD_TIMEOUT: Duration = Duration::from_secs(1);
/// While waiting for the page: the browser counts as closed once its debug
/// port has stopped answering for this long,
const PORT_GONE_AFTER: Duration = Duration::from_secs(2);
/// or once it has had no window at all for this long. Longer, because the
/// port can open before the first window does.
const NO_WINDOW_AFTER: Duration = Duration::from_secs(8);

impl BridgeController {
    pub async fn initialise(mut config: ProviderConfig) -> Result<Self> {
        let (event_tx, _) = broadcast::channel(64);

        // Already running with a debug port: that's the port to use, even
        // when it isn't the usual one.
        let running_port = ports::running_port(&ports::processes(), &config);
        if let Some(port) = running_port {
            config.debugging_port = port;
        }

        if music_client_running(config.debugging_port, &config.page_url).await? {
            // Ready to attach.
        } else if running_port.is_some() && debug_port_open(config.debugging_port).await {
            // Started with the debug port, but its page is missing for the
            // moment (e.g. mid-reload). It comes back by itself; restarting
            // here killed the user's client for nothing (seen live).
            info!(provider = %config.display_name, "Debug port open; waiting for the page");
            // A browser can also outlive the page's window (background mode,
            // another window of the profile), and then it doesn't come back.
            // Launching again opens the page in the running browser.
            if let Some(browser) = &config.browser
                && wait_for_page(&config, PAGE_RETURN_TIMEOUT, true)
                    .await
                    .is_err()
            {
                launch_browser_page(&config.executable_path, browser, config.debugging_port)?;
            }
        } else if let Some(browser) = &config.browser {
            // A page in the user's browser: open a window of our own and
            // never close the browser, which holds their other windows.
            config.debugging_port = ports::free_port(config.debugging_port).await;
            launch_browser_page(&config.executable_path, browser, config.debugging_port)?;
        } else {
            // Not running, or running without the debug port: (re)start it
            // with the port. Interrupts playback once, when Attune first
            // connects to a normally started client.
            // The usual port may belong to another program (e.g. a browser
            // started for debugging): then any free one.
            let mut sys = System::default();
            kill_music_client(&mut sys, &config.executable_path).await?;
            config.debugging_port = ports::free_port(config.debugging_port).await;
            launch_music_client(&config.executable_path, config.debugging_port)?;
        }

        // Wait for CDP to be ready
        match wait_for_page(&config, Duration::from_secs(30), false).await {
            // A window of this profile that is already open without the
            // debug port swallows the launch: the new window joins it.
            Err(Error::Timeout { .. }) if config.browser.is_some() => {
                return Err(Error::BrowserWindowUnavailable {
                    name: config.display_name.clone(),
                });
            }
            other => other?,
        }

        let mut controller = Self {
            config,
            browser: None,
            page: None,
            event_tx,
            handler_task: None,
            event_task: None,
            closed: Arc::new(AtomicBool::new(false)),
            watch_task: None,
        };

        controller.connect_cdp().await?;

        // Closing the browser window while Attune attaches would otherwise
        // be waited out in full.
        let port = controller.config.debugging_port;
        let window = controller.window_target();
        let attached = match window.clone() {
            Some(window) => tokio::select! {
                attached = controller.attach() => attached,
                () = client_gone(WATCH_INTERVAL, port, Some(window)) => {
                    Err(controller.closed_error())
                }
            },
            None => controller.attach().await,
        };
        if let Err(error) = attached {
            // Closing it also fails the calls in flight, in various ways.
            if window.is_some() && !client_present(port, window.as_deref()).await {
                return Err(controller.closed_error());
            }
            return Err(error);
        }

        controller.watch_task = Some(tokio::spawn(watch_client(
            WATCH_INTERVAL,
            port,
            window,
            controller.config.display_name.clone(),
            controller.closed.clone(),
            controller.event_tx.clone(),
        )));
        Ok(controller)
    }

    fn closed_error(&self) -> Error {
        Error::ProviderClosed {
            name: self.config.display_name.clone(),
        }
    }

    /// The attached page's target, for a provider in a browser: the browser
    /// can keep running without that window. A desktop app is its process.
    fn window_target(&self) -> Option<String> {
        self.config.browser.as_ref()?;
        let page = self.page.as_ref()?;
        Some(page.target_id().inner().clone())
    }

    /// Install the bridge in the connected page and let the app settle.
    async fn attach(&mut self) -> Result<()> {
        match self.install_bridge(FIRST_READY_TIMEOUT).await {
            Ok(()) => {}
            // A reload can still hang (it did, before worker auto-attach was
            // turned off); dropping the connection lets the page finish, so
            // attach once more from scratch.
            Err(Error::Timeout { .. }) => {
                warn!("The bridge didn't start; reconnecting and trying once more");
                self.disconnect_cdp();
                wait_for_page(&self.config, Duration::from_secs(30), true).await?;
                self.connect_cdp().await?;
                self.install_bridge(READY_TIMEOUT).await?;
            }
            Err(error) => return Err(error),
        }

        // Attaching reloaded the app: let it finish restoring itself, so
        // none of that looks like the user's doing. Not fatal: the runtime
        // settles again before relying on the state.
        if let Err(error) = self.settle().await {
            warn!(%error, "Settling the music client after attaching failed");
        }
        Ok(())
    }

    /// Whether the music client is gone (see [`BridgeEvent::Closed`]).
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    /// Wait for the app to finish restoring itself after the attach reload,
    /// then pause it and keep it paused. TIDAL plays on instead if the reload
    /// interrupted it (see the adapters' `settle`).
    pub async fn settle(&self) -> Result<()> {
        self.call_protocol("settle", &[json!({ "pause": true })])
            .await
            .map(drop)
    }

    /// Turn off what a session can't follow (shuffle, repeat, autoplay).
    /// Returns the user's previous settings for
    /// [`Self::restore_after_session`]; their shape is the adapter's business.
    pub async fn prepare_for_session(&self) -> Result<Value> {
        self.call_protocol("prepareForSession", &[]).await
    }

    /// Put back the settings [`Self::prepare_for_session`] returned.
    pub async fn restore_after_session(&self, previous: &Value) -> Result<()> {
        self.call_protocol("restoreAfterSession", std::slice::from_ref(previous))
            .await
            .map(drop)
    }

    /// Drop the CDP connection without calling into the page (which may not
    /// respond).
    fn disconnect_cdp(&mut self) {
        self.page = None;
        self.browser = None;
        if let Some(task) = self.event_task.take() {
            task.abort();
        }
        if let Some(task) = self.handler_task.take() {
            task.abort();
        }
    }

    pub async fn connect_cdp(&mut self) -> Result<()> {
        let cdp_url = format!("http://127.0.0.1:{}", self.config.debugging_port);
        info!(
            provider = %self.config.display_name,
            provider_id = ?self.config.id,
            cdp_port = self.config.debugging_port,
            "Connecting to provider renderer over CDP"
        );
        let (browser, mut handler) = Browser::connect(&cdp_url)
            .await
            .map_err(cdp("connect to the provider browser"))?;

        let handler_task = tokio::spawn(async move {
            while let Some(result) = handler.next().await {
                if let Err(err) = result {
                    error!(
                        error = %err,
                        error_debug = ?err,
                        "Chromiumoxide handler error"
                    );
                }
            }

            error!("Chromiumoxide handler stream ended");
        });

        let page = match self.find_page(&browser).await {
            Ok(page) => page,
            Err(error) => {
                handler_task.abort();
                return Err(error);
            }
        };

        self.browser = Some(browser);
        self.page = Some(page);
        self.handler_task = Some(handler_task);

        info!(provider = %self.config.display_name, "Connected to provider renderer");
        Ok(())
    }

    /// The provider's page, once Chromiumoxide has attached to it.
    ///
    /// The id comes from the debug port's list. `Browser::fetch_targets`
    /// attaches to every target again, in the old way whose session takes no
    /// commands, and that session can replace the page's working one: then
    /// every command fails or hangs. Seen live (2026-12-30) with a YouTube
    /// Music window whose advertisements had left a dozen frames behind.
    async fn find_page(&self, browser: &Browser) -> Result<Page> {
        const ATTEMPTS: u32 = 20;

        let target_id = cdp_targets(self.config.debugging_port)
            .await?
            .and_then(|targets| page_id(&targets, &self.config.page_url))
            .ok_or_else(|| Error::TargetNotFound {
                url: self.config.page_url.clone(),
            })?;

        // Try to get the page a few times with delays, because Chromiumoxide can be slow
        let mut attempt = 1;
        loop {
            match browser.get_page(target_id.clone().into()).await {
                Ok(page) => return Ok(page),
                Err(error) if attempt >= ATTEMPTS => {
                    return Err(cdp("attach to the provider page target")(error));
                }
                Err(_) => {
                    debug!(attempt, target_id, "Page not ready yet");
                    attempt += 1;
                    sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }

    #[allow(dead_code)]
    async fn reconnect(&mut self) -> Result<()> {
        self.page = None;
        self.browser = None;
        if let Some(task) = self.event_task.take() {
            task.abort();
        }
        if let Some(task) = self.handler_task.take() {
            task.abort();
        }

        self.connect_cdp().await?;

        info!("Reconnecting to browser");
        Ok(())
    }

    fn page(&self) -> Result<&Page> {
        self.page.as_ref().ok_or(Error::NotConnected)
    }

    /// Register the adapter, reload the page so it runs before the app's
    /// own scripts, and wait up to `ready_timeout` for it to report Ready.
    pub async fn install_bridge(&mut self, ready_timeout: Duration) -> Result<()> {
        let mut bridge_rx = self.event_tx.subscribe();

        let page = self.page()?;
        let bridge_source = self.config.bridge_script.clone();

        // Enable the CDP domains used by our event listeners.
        page.execute(PageEnableParams::default())
            .await
            .map_err(cdp("enable the Page domain"))?;
        page.execute(RuntimeEnableParams::default())
            .await
            .map_err(cdp("enable the Runtime domain"))?;
        page.execute(LogEnableParams::default())
            .await
            .map_err(cdp("enable the Log domain"))?;

        // chromiumoxide auto-attaches to the page's workers with "wait for
        // debugger on start". After the reload below, TIDAL's new workers
        // then sat paused and its renderer froze for about two minutes, so
        // the bridge never reported Ready (measured live: the same reload
        // over raw CDP was ready in 0.3 s). Attune doesn't use workers.
        let no_auto_attach = SetAutoAttachParams::builder()
            .auto_attach(false)
            .wait_for_debugger_on_start(false)
            .flatten(true)
            .build()
            .map_err(|message| Error::BridgeReported { message })?;
        page.execute(no_auto_attach)
            .await
            .map_err(cdp("turn off worker auto-attach"))?;

        // Chromium runs a hidden, silent page's timers once a second (later
        // once a minute), and doesn't load a song in a window that was never
        // shown: SoundCloud and YouTube Music then never started it, and
        // each seek cost a second (measured live). It counts as in front from
        // here on, also after the reload; the real focus stays where it is.
        if self.config.awake_in_background {
            if let Err(error) = page
                .execute(SetFocusEmulationEnabledParams::new(true))
                .await
            {
                warn!(%error, "Could not keep the page awake in the background");
            }
        }

        // Register listeners before reload.
        let mut binding_events = page
            .event_listener::<EventBindingCalled>()
            .await
            .map_err(cdp("subscribe to CDP binding events"))?;
        let mut console_events = page
            .event_listener::<EventConsoleApiCalled>()
            .await
            .map_err(cdp("subscribe to browser console events"))?;
        let mut exception_events = page
            .event_listener::<EventExceptionThrown>()
            .await
            .map_err(cdp("subscribe to JavaScript exception events"))?;
        let mut log_events = page
            .event_listener::<EventEntryAdded>()
            .await
            .map_err(cdp("subscribe to Chromium log events"))?;
        // A page that is playing may ask "Leave site?" before it reloads
        // (YouTube Music does, verified live), which would hold up the
        // reload below until someone answers.
        let mut dialog_events = page
            .event_listener::<EventJavascriptDialogOpening>()
            .await
            .map_err(cdp("subscribe to page dialog events"))?;
        let dialog_page = page.clone();
        let mut loading_events = page
            .event_listener::<EventFrameStartedLoading>()
            .await
            .map_err(cdp("subscribe to page loading events"))?;

        page.execute(AddBindingParams::new("__jamEvent"))
            .await
            .map_err(cdp("install the __jamEvent binding"))?;

        let script_id = page
            .evaluate_on_new_document(&bridge_source)
            .await
            .map_err(cdp("install the bridge init script"))?;

        info!(?script_id, "Bridge init script registered");

        let event_tx = self.event_tx.clone();

        let event_task = tokio::spawn(async move {
            let (mut binding_open, mut console_open, mut exception_open, mut log_open) =
                (true, true, true, true);
            let mut dialog_open = true;

            loop {
                if !(binding_open || console_open || exception_open || log_open) {
                    break;
                }

                tokio::select! {
                    event = dialog_events.next(), if dialog_open => {
                        match event {
                            Some(event) if event.r#type == DialogType::Beforeunload => {
                                debug!("Confirming the page's leave dialog");
                                if let Err(error) = dialog_page
                                    .execute(HandleJavaScriptDialogParams::new(true))
                                    .await
                                {
                                    warn!(%error, "Could not confirm the page's leave dialog");
                                }
                            }
                            Some(_) => {}
                            None => dialog_open = false,
                        }
                    }

                    event = binding_events.next(), if binding_open => {
                        match event {
                            Some(event) if event.name == "__jamEvent" => {
                                match serde_json::from_str::<BridgeEvent>(&event.payload) {
                                    Ok(event) => {
                                        debug!(?event, "Bridge event");
                                        let _ = event_tx.send(event);
                                    }
                                    Err(err) => {
                                        error!(
                                            %err,
                                            payload = %event.payload,
                                            "Invalid bridge event"
                                        );
                                    }
                                }
                            }
                            Some(_) => {}
                            None => binding_open = false,
                        }
                    }

                    event = console_events.next(), if console_open => {
                        match event {
                            Some(event) => {
                                let kind = format!("{:?}", event.r#type);
                                let ours = involves_adapter(event.stack_trace.as_ref());

                                match kind.as_str() {
                                    "Error" | "Assert" | "Warning" if !ours => {
                                        debug!(?event, "Music app console");
                                    }
                                    "Error" | "Assert" => {
                                        error!(?event, "Browser console error");
                                    }
                                    "Warning" => {
                                        warn!(?event, "Browser console warning");
                                    }
                                    _ => {
                                        debug!(?event, "Browser console");
                                    }
                                }
                            }
                            None => console_open = false,
                        }
                    }

                    event = exception_events.next(), if exception_open => {
                        match event {
                            Some(event) => {
                                let details = &event.exception_details;
                                if details.url.as_deref().is_none_or(str::is_empty)
                                    || involves_adapter(details.stack_trace.as_ref())
                                {
                                    error!(?details, "Uncaught JavaScript exception");
                                } else {
                                    debug!(?details, "Uncaught exception in the music app");
                                }
                            }
                            None => exception_open = false,
                        }
                    }

                    event = log_events.next(), if log_open => {
                        match event {
                            Some(event) => {
                                debug!(?event, "Chromium log entry");
                            }
                            None => log_open = false,
                        }
                    }
                }
            }

            warn!("All browser event streams ended");
        });

        if let Some(script) = self.config.before_reload {
            // Best effort: a page that doesn't answer is reloaded anyway.
            match timeout(BEFORE_RELOAD_TIMEOUT, self.eval_value(script)).await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => warn!(%error, "Preparing the page for its reload failed"),
                Err(_) => warn!("Preparing the page for its reload timed out"),
            }
        }

        // Use the raw CDP reload command rather than Page::reload(), which
        // also performs chromiumoxide's navigation wait. The init script
        // registered above still runs before page scripts/resources.
        info!("Requesting page reload to execute bridge");
        if let Err(error) = page.execute(ReloadParams::default()).await {
            event_task.abort();
            return Err(cdp("reload the provider page")(error));
        }

        info!("Reload requested; waiting for bridge Ready");
        let deadline = tokio::time::Instant::now() + ready_timeout;
        // Verified live (TIDAL 2.48): after a while TIDAL ignored
        // `Page.reload` completely (no navigation within 90 s), while
        // `location.reload()` from the page reloaded it at once. The init
        // script runs either way.
        let fallback_at = tokio::time::Instant::now() + RELOAD_FALLBACK_AFTER;
        let mut navigating = false;
        let mut fell_back = false;

        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => {
                    event_task.abort();
                    return Err(Error::Timeout { context: "receive the bridge Ready event" });
                }

                event = loading_events.next(), if !navigating => {
                    navigating = event.is_some();
                    if event.is_none() {
                        fell_back = true; // no events to go by; don't guess
                    }
                }

                _ = tokio::time::sleep_until(fallback_at), if !navigating && !fell_back => {
                    fell_back = true;
                    warn!("The page ignored the reload; reloading it from the page instead");
                    let reload = EvaluateParams::builder()
                        .expression("setTimeout(() => location.reload(), 0)")
                        .build()
                        .map_err(|message| Error::BridgeReported { message })?;
                    if let Err(error) = page.execute(reload).await {
                        warn!(%error, "Could not reload the page from the page");
                    }
                }


                event = bridge_rx.recv() => {
                    match event {
                        Ok(BridgeEvent::Ready) => {
                            info!("Bridge ready");
                            self.event_task = Some(event_task);

                            let version = self
                                .eval_value("window.__ATTUNE_BRIDGE_V1__?.version ?? null")
                                .await?
                                .and_then(|value| value.as_u64());
                            if version != Some(1) {
                                if let Some(task) = self.event_task.take() {
                                    task.abort();
                                }
                                return Err(Error::UnsupportedBridgeVersion { found: version });
                            }

                            return Ok(());
                        }

                        Ok(BridgeEvent::Error(error)) => {
                            event_task.abort();
                            return Err(Error::BridgeReported { message: error });
                        }

                        Ok(event) => {
                            debug!(?event, "Bridge event before Ready");
                        }

                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            warn!(n, "Bridge event receiver lagged");
                        }

                        Err(broadcast::error::RecvError::Closed) => {
                            event_task.abort();
                            return Err(Error::EventChannelClosed);
                        }
                    }
                }
            }
        }
    }

    /// Which provider this controller is attached to.
    pub fn provider_id(&self) -> crate::structs::ProviderId {
        self.config.id
    }

    pub fn subscribe(&self) -> broadcast::Receiver<BridgeEvent> {
        self.event_tx.subscribe()
    }

    pub async fn eval_value(&self, expression: &str) -> Result<Option<Value>> {
        // A closed client doesn't answer; fail at once instead of waiting
        // for CDP's own timeout on every call.
        if self.is_closed() {
            return Err(Error::ProviderClosed {
                name: self.config.display_name.clone(),
            });
        }
        let page = self.page()?;
        // Marked as a user gesture: browsers refuse to start playback from
        // a script otherwise (verified live with YouTube Music), and the
        // calls made here are the user's session at work.
        let params = EvaluateParams::builder()
            .expression(expression)
            .await_promise(true)
            .return_by_value(true)
            .user_gesture(true)
            .build()
            .map_err(|message| Error::BridgeReported { message })?;
        let result = page
            .evaluate(params)
            .await
            .map_err(cdp("evaluate a renderer expression"))?;

        Ok(result.into_value::<Value>().ok())
    }

    /// Call a method on the legacy provider bridge API (`window.bridge`).
    /// The CDP transport stays provider-neutral; only the injected script
    /// implements the method's provider-specific behavior.
    async fn call_bridge(&self, method: &'static str, args: &[Value]) -> Result<Value> {
        self.call_api("window.bridge", method, args).await
    }

    /// Call a method on the shared protocol API exposed by each provider script.
    async fn call_protocol(&self, method: &'static str, args: &[Value]) -> Result<Value> {
        self.call_api("window.__ATTUNE_BRIDGE_V1__", method, args)
            .await
    }

    /// Returns the method's value; a void JavaScript method yields `Value::Null`.
    async fn call_api(
        &self,
        api_expression: &str,
        method: &'static str,
        args: &[Value],
    ) -> Result<Value> {
        let method_json = serde_json::to_string(method)?;
        let args_json = serde_json::to_string(args)?;
        // Return an explicit envelope so a JS exception is never confused
        // with a successful `undefined` return value from a void method.
        // Adapters may attach a string `code` and JSON `details` to an error
        // to report an expected, structured failure (see `bridge_failure`).
        let expression = format!(
            "(async () => {{ try {{ const api = {api_expression}; if (!api) throw new Error('Bridge API is unavailable'); const fn = api[{method_json}]; if (typeof fn !== 'function') throw new Error('Bridge method is unavailable: ' + {method_json}); const value = await fn.apply(api, {args_json}); return {{ __attuneBridgeResult: true, ok: true, value: value === undefined ? null : value }}; }} catch (error) {{ return {{ __attuneBridgeResult: true, ok: false, error: String(error?.stack ?? (error && typeof error === 'object' ? JSON.stringify(error) : error)), message: String(error?.message ?? (error && typeof error === 'object' ? JSON.stringify(error) : error)), code: typeof error?.code === 'string' ? error.code : null, details: error?.details ?? null }}; }} }})()"
        );
        let invalid = || Error::InvalidBridgeResponse {
            method,
            source: None,
        };
        let mut result = self.eval_value(&expression).await?.ok_or_else(invalid)?;

        if result["__attuneBridgeResult"] != true {
            return Err(invalid());
        }
        if result["ok"] != true {
            return Err(bridge_failure(method, result));
        }

        Ok(result["value"].take())
    }

    async fn call_protocol_value<T: DeserializeOwned>(
        &self,
        method: &'static str,
        args: &[Value],
    ) -> Result<T> {
        let value = self.call_protocol(method, args).await?;
        parse_bridge_value(method, value)
    }

    /// Read the current provider state in the shared, provider-independent format.
    pub async fn get_session_state(&self) -> Result<SessionMusicState> {
        self.call_protocol_value("getState", &[]).await
    }

    /// Apply an authoritative session snapshot to the connected music client.
    ///
    /// Upcoming entries the provider cannot find are skipped and reported in
    /// the outcome. If the *current* entry cannot be found, nothing changes
    /// and [`Error::TrackUnavailable`] is returned.
    pub async fn apply_snapshot(&self, snapshot: &SessionSnapshot) -> Result<ApplyOutcome> {
        if snapshot.protocol_version != crate::protocol::PROTOCOL_VERSION {
            return Err(Error::UnsupportedProtocolVersion {
                found: snapshot.protocol_version,
            });
        }
        self.call_protocol_value("applySnapshot", &[serde_json::to_value(&snapshot.state)?])
            .await
    }

    /// Apply one accepted provider-independent session operation. Reports
    /// unavailable entries the same way as [`Self::apply_snapshot`].
    pub async fn apply_operation(&self, operation: &SessionOperation) -> Result<ApplyOutcome> {
        self.call_protocol_value("applyOperation", &[serde_json::to_value(operation)?])
            .await
    }

    /// Look these entries up without changing the queue, so that loading
    /// them later is quick. Runs beside queue changes, not after them.
    /// Reports the entries the provider can't find.
    pub async fn prefetch(&self, entries: &[QueueEntry]) -> Result<ApplyOutcome> {
        self.call_protocol_value("prefetch", &[serde_json::to_value(entries)?])
            .await
    }

    /// What interrupts the music app now (see the adapters' `interruption`).
    pub async fn interruption(&self) -> Result<Option<Interruption>> {
        self.call_protocol_value("interruption", &[]).await
    }

    /// Switch the music app's autoplay, as the user asked in Attune (see the
    /// adapters' `setAutoplay`).
    pub async fn set_autoplay(&self, enabled: bool) -> Result<()> {
        self.call_protocol("setAutoplay", &[json!(enabled)])
            .await
            .map(drop)
    }

    /// What the music app's autoplay would play after this entry's song
    /// (see the adapters' `recommend`), best first.
    pub async fn recommend(&self, entry: &QueueEntry) -> Result<Vec<TrackDescriptor>> {
        self.call_protocol_value("recommend", &[serde_json::to_value(entry)?])
            .await
    }

    /// Dispose the renderer adapter. This does not terminate the music client.
    pub async fn dispose(&mut self) -> Result<()> {
        // Disconnecting on purpose isn't the client going away.
        if let Some(task) = self.watch_task.take() {
            task.abort();
        }
        if self.page.is_some() && !self.is_closed() {
            let _ = self.call_protocol("dispose", &[]).await;
        }
        self.page = None;
        self.browser = None;
        if let Some(task) = self.event_task.take() {
            task.abort();
        }
        if let Some(task) = self.handler_task.take() {
            task.abort();
        }
        Ok(())
    }

    pub async fn get_playstate(&self) -> Result<PlayState> {
        let value = self.call_bridge("getPlayState", &[]).await?;
        parse_bridge_value("getPlayState", value)
    }

    pub async fn play_track(&self, track: Track) -> Result<()> {
        self.call_bridge("playTrack", &[json!(track)]).await?;

        Ok(())
    }

    pub async fn pause(&self) -> Result<()> {
        self.call_bridge("pause", &[]).await?;

        Ok(())
    }

    pub async fn resume(&self) -> Result<()> {
        self.call_bridge("resume", &[]).await?;

        Ok(())
    }

    pub async fn seek(&self, position_ms: u64) -> Result<()> {
        self.call_bridge("seek", &[json!(position_ms)]).await?;

        Ok(())
    }

    pub async fn next(&self) -> Result<()> {
        self.call_bridge("next", &[]).await?;

        Ok(())
    }

    pub async fn previous(&self) -> Result<()> {
        self.call_bridge("previous", &[]).await?;

        Ok(())
    }

    pub async fn add_to_queue(&self, tracks: Vec<Track>) -> Result<()> {
        self.call_bridge("addToQueue", &[json!(tracks)]).await?;

        Ok(())
    }

    pub async fn move_queue_item(&self, from_index: u16, to_index: u16) -> Result<()> {
        self.call_bridge("moveQueueItem", &[json!(from_index), json!(to_index)])
            .await?;

        Ok(())
    }

    pub async fn remove_from_queue(&self, index: u16) -> Result<()> {
        self.call_bridge("removeFromQueue", &[json!(index)]).await?;

        Ok(())
    }
}

/// Map a failed bridge envelope to a typed error. Adapter error codes are the
/// JS→Rust equivalent of enum variants; unknown codes are plain failures.
fn bridge_failure(method: &'static str, mut result: Value) -> Error {
    fn text(value: &Value, key: &str) -> Option<String> {
        value[key].as_str().map(str::to_owned)
    }

    if result["code"] == "trackUnavailable" {
        let message = text(&result, "message").unwrap_or_else(|| "track unavailable".to_owned());
        return match serde_json::from_value(result["details"]["entryIds"].take()) {
            Ok(entry_ids) => Error::TrackUnavailable { entry_ids, message },
            Err(source) => Error::InvalidBridgeResponse {
                method,
                source: Some(source),
            },
        };
    }

    let message = text(&result, "error").unwrap_or_else(|| "unknown JavaScript error".to_owned());
    Error::BridgeCallFailed { method, message }
}

fn parse_bridge_value<T: DeserializeOwned>(method: &'static str, value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|source| Error::InvalidBridgeResponse {
        method,
        source: Some(source),
    })
}

/// Wait for the provider's page to show up on the debug port. A browser that
/// is closed meanwhile ends the wait: `was_open` says it already ran, else
/// it's first given the time to start.
async fn wait_for_page(config: &ProviderConfig, timeout: Duration, was_open: bool) -> Result<()> {
    let deadline = Instant::now() + timeout;
    let mut was_open = was_open;
    let mut closed_since: Option<Instant> = None;

    info!("Waiting for CDP...");

    loop {
        let targets = cdp_targets(config.debugging_port).await?;
        if targets
            .as_ref()
            .is_some_and(|targets| has_page(targets, &config.page_url))
        {
            return Ok(());
        }
        if config.browser.is_some() {
            was_open |= targets.is_some();
            let gone_after = match &targets {
                None if was_open => Some(PORT_GONE_AFTER),
                Some(targets) if !has_page(targets, "") => Some(NO_WINDOW_AFTER),
                _ => None,
            };
            if let Some(gone_after) = gone_after {
                if closed_since.get_or_insert_with(Instant::now).elapsed() >= gone_after {
                    return Err(Error::ProviderClosed {
                        name: config.display_name.clone(),
                    });
                }
            } else {
                closed_since = None;
            }
        }
        if Instant::now() >= deadline {
            return Err(Error::Timeout {
                context: "find the provider page on the CDP port",
            });
        }
        sleep(Duration::from_millis(100)).await;
    }
}

fn launch_music_client(path: &Path, debugging_port: u16) -> Result<()> {
    // Detach the music client from our stdio: it outlives us, and inherited
    // handles kept our output pipes open after we exited (seen live).
    Command::new(path)
        .arg(format!("--remote-debugging-port={debugging_port}"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|source| Error::LaunchFailed {
            path: path.to_path_buf(),
            source,
        })?;

    let executable_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("music client");
    info!("Launching {executable_name} with remote debugging enabled");
    Ok(())
}

/// Open a provider's page as an app window of the browser, in the profile
/// kept for it. The user signs in there; the profile remembers it.
fn launch_browser_page(path: &Path, browser: &BrowserPage, debugging_port: u16) -> Result<()> {
    let launch_failed = |source| Error::LaunchFailed {
        path: path.to_path_buf(),
        source,
    };
    std::fs::create_dir_all(&browser.profile_dir).map_err(launch_failed)?;

    let args = [
        format!("--user-data-dir={}", browser.profile_dir.display()),
        format!("--remote-debugging-port={debugging_port}"),
        // Lets the session start playback without a click in the page.
        "--autoplay-policy=no-user-gesture-required".to_owned(),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        format!("--app={}", browser.start_url),
    ];
    spawn_outside_job(path, &args).map_err(launch_failed)?;
    info!("Opened {} in a browser window", browser.start_url);
    Ok(())
}

/// Start the browser outside any job object Attune runs in.
///
/// Verified live: started by an Attune that `cargo run` (and so `tauri dev`)
/// had launched, the browser could play no media at all, not even a WAV
/// made in the page (its `<audio>` stayed at "loading"). With cargo's exact
/// environment, from a shell, it played; so it is cargo's job object, which
/// its children inherit. That job doesn't allow breaking away either, so
/// then Windows' shell (Explorer) starts the browser: `ShellExecute` runs in
/// Explorer's process, outside our job. The browser is the user's and
/// outlives Attune anyway.
#[cfg(windows)]
fn spawn_outside_job(path: &Path, args: &[String]) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut command = Command::new(path);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match command.creation_flags(CREATE_BREAKAWAY_FROM_JOB).spawn() {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {}
        Err(error) => return Err(error),
    }

    // The job doesn't allow breaking away: let Explorer start it.
    let quoted = |text: &str| format!("'{}'", text.replace('\'', "''"));
    let line = args
        .iter()
        .map(|arg| {
            if arg.contains([' ', '\t']) {
                format!("\"{arg}\"")
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let script = format!(
        "(New-Object -ComObject Shell.Application).ShellExecute({}, {}, '', 'open', 1)",
        quoted(&path.display().to_string()),
        quoted(&line),
    );
    let shell = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    match shell {
        Ok(status) if status.success() => {
            info!("Started the browser through the shell, outside Attune's job");
            Ok(())
        }
        _ => {
            info!("Starting the browser inside Attune's job (the shell couldn't start it)");
            command.creation_flags(0).spawn().map(drop)
        }
    }
}

#[cfg(not(windows))]
fn spawn_outside_job(path: &Path, args: &[String]) -> std::io::Result<()> {
    Command::new(path)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(drop)
}

/// Whether something answers the CDP HTTP endpoint on `debugging_port`.
async fn debug_port_open(debugging_port: u16) -> bool {
    let url = format!("http://127.0.0.1:{debugging_port}/json/version");
    let Some(client) = debug_port_client() else {
        return false;
    };
    client
        .get(&url)
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

/// A listening port on this computer accepts within a millisecond.
/// Measured on Windows (2026-11-18): connecting to a port nobody listens on
/// isn't refused at once but retried, and fails only after 2.0 s. Checking
/// the music apps' debug ports one after another, that made the connect
/// screen wait 5 s on start.
const DEBUG_PORT_CONNECT_TIMEOUT: Duration = Duration::from_millis(250);

/// HTTP client for the music apps' local debug ports.
fn debug_port_client() -> Option<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(DEBUG_PORT_CONNECT_TIMEOUT)
        .timeout(Duration::from_secs(2))
        .build()
        .ok()
}

/// Whether the client is still there: its debug port answers and, for a
/// `window` in a browser, that window is still open. The window is known by
/// its target, not its address: signing in can take it to another site.
async fn client_present(debugging_port: u16, window: Option<&str>) -> bool {
    let Some(window) = window else {
        return debug_port_open(debugging_port).await;
    };
    matches!(
        cdp_targets(debugging_port).await,
        Ok(Some(targets)) if targets.iter().any(|target| target["id"] == window)
    )
}

/// Returns once the client is gone (see [`client_present`]).
async fn client_gone(interval: Duration, debugging_port: u16, window: Option<String>) {
    let mut misses = 0;
    while misses < WATCH_MISSES {
        sleep(interval).await;
        if client_present(debugging_port, window.as_deref()).await {
            misses = 0;
        } else {
            misses += 1;
        }
    }
}

/// Watch the connected client. Once it's gone (closed, or reopened normally,
/// which starts it without the debug port), mark the controller closed and
/// send [`BridgeEvent::Closed`].
async fn watch_client(
    interval: Duration,
    debugging_port: u16,
    window: Option<String>,
    name: String,
    closed: Arc<AtomicBool>,
    events: broadcast::Sender<BridgeEvent>,
) {
    client_gone(interval, debugging_port, window).await;
    warn!(provider = %name, "The music client is gone");
    closed.store(true, Ordering::Relaxed);
    let _ = events.send(BridgeEvent::Closed);
}

pub(crate) async fn music_client_running(debugging_port: u16, page_url: &str) -> Result<bool> {
    Ok(cdp_targets(debugging_port)
        .await?
        .is_some_and(|targets| has_page(&targets, page_url)))
}

/// Whether one of the targets is a page whose address contains `page_url`.
fn has_page(targets: &[Value], page_url: &str) -> bool {
    page_id(targets, page_url).is_some()
}

/// The id of the first page whose address contains `page_url`.
fn page_id(targets: &[Value], page_url: &str) -> Option<String> {
    targets.iter().find(|target| {
        target["type"] == "page"
            && target["url"]
                .as_str()
                .is_some_and(|url| url.contains(page_url))
    })?["id"]
        .as_str()
        .map(str::to_owned)
}

/// What the debug port lists (pages, workers, ...), or `None` when nothing
/// answers there.
async fn cdp_targets(debugging_port: u16) -> Result<Option<Vec<Value>>> {
    let url = format!("http://127.0.0.1:{debugging_port}/json/list");

    let Some(client) = debug_port_client() else {
        return Ok(None);
    };
    let response = match client.get(&url).send().await {
        Ok(response) => response,
        Err(_) => return Ok(None),
    };

    if !response.status().is_success() {
        return Ok(None);
    }

    response
        .json()
        .await
        .map(Some)
        .map_err(|source| Error::Http {
            context: "read the CDP target list",
            source,
        })
}

async fn kill_music_client(sys: &mut System, path: &Path) -> Result<()> {
    let exe = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Error::InvalidExecutablePath {
            path: path.to_path_buf(),
        })?;
    let status = Command::new("taskkill")
        .args(["/IM", exe, "/T", "/F"])
        .status()
        .map_err(|source| Error::KillFailed {
            exe: exe.to_owned(),
            source,
        })?;

    // Exit code 128 = The process "TIDAL.exe" was not found.
    if let Some(128) = status.code() {
        info!("No active {exe} process found");
        return Ok(());
    }

    if !status.success() {
        return Err(Error::KillCommandFailed {
            exe: exe.to_owned(),
            status,
        });
    }

    let timeout = Duration::from_secs(5);
    let start = Instant::now();

    loop {
        sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);

        let still_running = sys
            .processes_by_exact_name(OsStr::new(exe))
            .next()
            .is_some();

        if !still_running {
            info!("{exe} process dead");
            return Ok(());
        }

        if start.elapsed() >= timeout {
            return Err(Error::ProcessStillRunning {
                exe: exe.to_owned(),
                timeout_secs: timeout.as_secs(),
            });
        }

        sleep(Duration::from_millis(100)).await;
    }
}

impl Drop for BridgeController {
    fn drop(&mut self) {
        if let Some(task) = self.watch_task.take() {
            task.abort();
        }
        if let Some(task) = self.event_task.take() {
            task.abort();
        }
        if let Some(task) = self.handler_task.take() {
            task.abort();
        }
    }
}

/// Whether an injected script took part: those have no URL, unlike the
/// music app's own. The app's errors aren't Attune's to report.
fn involves_adapter(stack: Option<&StackTrace>) -> bool {
    stack.is_some_and(|stack| stack.call_frames.iter().any(|frame| frame.url.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_injected_scripts_have_no_url() {
        let stack = |urls: &[&str]| -> StackTrace {
            let frames: Vec<_> = urls
                .iter()
                .map(|url| {
                    serde_json::json!({
                        "functionName": "", "scriptId": "1", "url": url,
                        "lineNumber": 0, "columnNumber": 0,
                    })
                })
                .collect();
            serde_json::from_value(serde_json::json!({ "callFrames": frames })).unwrap()
        };
        let app = "https://desktop.tidal.com/assets/vendor.js";
        assert!(!involves_adapter(Some(&stack(&[app, app]))));
        // TIDAL wraps `console`, so its frame is on top of the adapter's.
        assert!(involves_adapter(Some(&stack(&[app, ""]))));
        assert!(!involves_adapter(None));
    }

    /// A stand-in debug port that answers every request with `body` (which
    /// can change) until it's dropped.
    async fn fake_debug_port(
        body: Arc<std::sync::Mutex<String>>,
    ) -> (u16, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut request = [0u8; 1024];
                let _ = socket.read(&mut request).await;
                let body = body.lock().unwrap().clone();
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        (port, server)
    }

    #[tokio::test]
    async fn a_closed_client_is_noticed_once_its_port_stops_answering() {
        let (port, server) = fake_debug_port(targets(json!({}))).await;
        let closed = Arc::new(AtomicBool::new(false));
        let (events, mut received) = broadcast::channel(4);
        let watcher = tokio::spawn(watch_client(
            Duration::from_millis(50),
            port,
            None,
            "Test".to_owned(),
            closed.clone(),
            events,
        ));

        // Still running: nothing happens.
        sleep(Duration::from_millis(300)).await;
        assert!(!closed.load(Ordering::Relaxed));
        assert!(received.try_recv().is_err());

        // Closed (or reopened without the port).
        server.abort();
        tokio::time::timeout(Duration::from_secs(5), watcher)
            .await
            .expect("the watcher notices")
            .unwrap();
        assert!(closed.load(Ordering::Relaxed));
        assert!(matches!(received.try_recv(), Ok(BridgeEvent::Closed)));
    }

    /// A stand-in browser with one page, answering as Edge did (2026-12-30):
    /// the session of an attach without `flatten` takes no commands. Returns
    /// its port and, for each attach, whether it was flattened.
    async fn fake_browser(page_url: &'static str) -> (u16, Arc<std::sync::Mutex<Vec<bool>>>) {
        use futures_util::{SinkExt, StreamExt};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_tungstenite::tungstenite::Message;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let attaches = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = attaches.clone();
        let info = json!({
            "targetId": "page", "type": "page", "title": "", "url": page_url,
            "attached": false, "canAccessOpener": false,
        });

        let devtools = move |mut request: Value| -> Vec<Value> {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let session = request["sessionId"].take();
            let mut events = Vec::new();
            let mut answer = json!({ "id": request["id"], "result": {} });
            if session == "unflattened" {
                answer = json!({
                    "id": request["id"],
                    "error": { "code": -32001, "message": "Session with given id not found." },
                });
            } else if !session.is_null() {
                answer["sessionId"] = session;
            }
            match method.as_str() {
                "Target.setDiscoverTargets" => events.push(json!({
                    "method": "Target.targetCreated", "params": { "targetInfo": info },
                })),
                "Target.getTargets" => answer["result"] = json!({ "targetInfos": [info] }),
                "Target.attachToTarget" => {
                    let flatten = request["params"]["flatten"] == true;
                    seen.lock().unwrap().push(flatten);
                    let session = if flatten { "flattened" } else { "unflattened" };
                    events.push(json!({
                        "method": "Target.attachedToTarget",
                        "params": {
                            "sessionId": session, "targetInfo": info, "waitingForDebugger": false,
                        },
                    }));
                    answer["result"] = json!({ "sessionId": session });
                }
                "Page.getFrameTree" if answer["error"].is_null() => {
                    answer["result"] = json!({ "frameTree": { "frame": {
                        "id": "page", "loaderId": "1", "url": page_url, "domainAndRegistry": "",
                        "securityOrigin": page_url, "mimeType": "text/html",
                        "secureContextType": "Secure",
                        "crossOriginIsolatedContextType": "NotIsolated", "gatedAPIFeatures": [],
                    } } });
                }
                _ => {}
            }
            events.push(answer);
            events
        };

        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut start = [0u8; 1024];
                let read = socket.peek(&mut start).await.unwrap();
                let start = String::from_utf8_lossy(&start[..read]).to_lowercase();
                if start.contains("upgrade: websocket") {
                    let devtools = devtools.clone();
                    tokio::spawn(async move {
                        let mut socket = tokio_tungstenite::accept_async(socket).await.unwrap();
                        while let Some(Ok(Message::Text(text))) = socket.next().await {
                            for message in devtools(serde_json::from_str(&text).unwrap()) {
                                let _ = socket.send(Message::text(message.to_string())).await;
                            }
                        }
                    });
                    continue;
                }
                let body = if start.starts_with("get /json/version") {
                    json!({
                        "Browser": "Edg/1", "Protocol-Version": "1.3", "User-Agent": "",
                        "V8-Version": "1", "WebKit-Version": "1",
                        "webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}/devtools"),
                    })
                } else {
                    json!([
                        { "id": "frame", "type": "iframe", "url": page_url },
                        { "id": "page", "type": "page", "url": page_url },
                    ])
                }
                .to_string();
                let _ = socket.read(&mut [0u8; 1024]).await;
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        (port, attaches)
    }

    #[tokio::test]
    async fn the_page_is_attached_to_once_in_a_session_that_takes_commands() {
        // Attached to twice, a page with many frames got the wrong session
        // in about half the tries (measured, 136 of 300).
        let (port, attaches) = fake_browser("https://music.apple.com/us/new").await;
        let mut controller = BridgeController {
            config: browser_config(port),
            browser: None,
            page: None,
            event_tx: broadcast::channel(4).0,
            handler_task: None,
            event_task: None,
            closed: Arc::new(AtomicBool::new(false)),
            watch_task: None,
        };
        let enabled = timeout(Duration::from_secs(10), async {
            controller.connect_cdp().await?;
            controller
                .page()?
                .execute(PageEnableParams::default())
                .await
                .map_err(cdp("enable the Page domain"))
        })
        .await
        .expect("it doesn't hang");
        assert!(enabled.is_ok(), "{:?}", enabled.err());
        assert_eq!(*attaches.lock().unwrap(), [true]);
    }

    fn targets(list: Value) -> Arc<std::sync::Mutex<String>> {
        Arc::new(std::sync::Mutex::new(list.to_string()))
    }

    fn browser_config(port: u16) -> ProviderConfig {
        let mut config = crate::providers::apple_music().unwrap();
        config.debugging_port = port;
        config
    }

    #[tokio::test]
    async fn a_closed_window_is_noticed_while_its_browser_keeps_running() {
        let list = targets(json!([
            { "id": "music", "type": "page", "url": "https://music.apple.com/us/new" },
        ]));
        let (port, _server) = fake_debug_port(list.clone()).await;
        let gone = tokio::spawn(client_gone(
            Duration::from_millis(50),
            port,
            Some("music".to_owned()),
        ));

        // Signing in on another site: still the same window.
        *list.lock().unwrap() =
            json!([{ "id": "music", "type": "page", "url": "https://example.com/" }]).to_string();
        sleep(Duration::from_millis(300)).await;
        assert!(!gone.is_finished());

        *list.lock().unwrap() =
            json!([{ "id": "other", "type": "page", "url": "about:blank" }]).to_string();
        tokio::time::timeout(Duration::from_secs(5), gone)
            .await
            .expect("the closed window is noticed")
            .unwrap();
    }

    #[tokio::test]
    async fn waiting_for_the_page_ends_when_the_browser_closes() {
        let (port, server) = fake_debug_port(targets(json!([
            { "id": "other", "type": "page", "url": "about:blank" },
        ])))
        .await;
        let config = browser_config(port);
        let waiting =
            tokio::spawn(
                async move { wait_for_page(&config, Duration::from_secs(30), false).await },
            );
        sleep(Duration::from_millis(300)).await;
        assert!(!waiting.is_finished());

        server.abort();
        let result = tokio::time::timeout(Duration::from_secs(10), waiting)
            .await
            .expect("it doesn't wait out the timeout")
            .unwrap();
        assert!(matches!(result, Err(Error::ProviderClosed { .. })));
    }

    fn failed_envelope(code: Value, details: Value) -> Value {
        json!({
            "__attuneBridgeResult": true,
            "ok": false,
            "error": "Error: boom\n    at adapter.js:1:1",
            "message": "boom",
            "code": code,
            "details": details,
        })
    }

    #[test]
    fn track_unavailable_code_maps_to_typed_error() {
        let envelope = failed_envelope(
            json!("trackUnavailable"),
            json!({ "entryIds": ["current", "later"] }),
        );
        match bridge_failure("applySnapshot", envelope) {
            Error::TrackUnavailable { entry_ids, message } => {
                assert_eq!(entry_ids, ["current", "later"]);
                assert_eq!(message, "boom", "uses the message, not the stack");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn malformed_track_unavailable_details_are_an_invalid_response() {
        let envelope = failed_envelope(json!("trackUnavailable"), json!({ "entryIds": "nope" }));
        assert!(matches!(
            bridge_failure("applySnapshot", envelope),
            Error::InvalidBridgeResponse {
                method: "applySnapshot",
                source: Some(_)
            }
        ));
    }

    #[test]
    fn uncoded_and_unknown_codes_are_plain_call_failures() {
        for code in [Value::Null, json!("somethingElse")] {
            match bridge_failure("applyOperation", failed_envelope(code, Value::Null)) {
                Error::BridgeCallFailed { method, message } => {
                    assert_eq!(method, "applyOperation");
                    assert!(
                        message.contains("adapter.js"),
                        "keeps the stack for debugging"
                    );
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn apply_outcome_uses_camel_case() {
        let outcome: ApplyOutcome =
            serde_json::from_value(json!({ "unavailableEntryIds": ["x"] })).expect("deserialize");
        assert_eq!(outcome.unavailable_entry_ids, ["x"]);
    }
}
