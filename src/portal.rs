use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use futures_util::StreamExt;
use zbus::names::UniqueName;
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Proxy, Variant};

use crate::config::{PasteMethod, ShortcutsConfig, State};
use crate::daemon::Cmd;

const PORTAL_BUS: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const REGISTRY_IFACE: &str = "org.freedesktop.host.portal.Registry";
const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
const RD_IFACE: &str = "org.freedesktop.portal.RemoteDesktop";
const GS_IFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
const NOTIFY_BUS: &str = "org.freedesktop.Notifications";
const NOTIFY_PATH: &str = "/org/freedesktop/Notifications";
const NOTIFY_IFACE: &str = "org.freedesktop.Notifications";
const APP_ID: &str = "org.tinyasr.Dictate";

// Linux evdev keycodes (input-event-codes.h)
const KEY_LEFTCTRL: i32 = 29;
const KEY_LEFTSHIFT: i32 = 42;
const KEY_V: i32 = 47;

static TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_token(prefix: &str) -> String {
    let n = TOKEN_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("tinyasr_{prefix}_{}_{n}", std::process::id())
}

fn sender_segment(conn: &Connection) -> Result<String, String> {
    let unique: &UniqueName<'_> = conn
        .unique_name()
        .ok_or_else(|| "dbus connection missing unique name".to_string())?;
    Ok(unique.as_str().trim_start_matches(':').replace('.', "_"))
}

fn expected_request_path(sender: &str, token: &str) -> Result<OwnedObjectPath, String> {
    OwnedObjectPath::try_from(format!(
        "/org/freedesktop/portal/desktop/request/{sender}/{token}"
    ))
    .map_err(|e| format!("invalid request path: {e}"))
}

async fn wait_portal_response<F, Fut>(
    conn: &Connection,
    token: &str,
    call: F,
) -> Result<(u32, HashMap<String, OwnedVariant>), String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<OwnedObjectPath, String>>,
{
    let sender = sender_segment(conn)?;
    let req_path = expected_request_path(&sender, token)?;
    let req_proxy = Proxy::new(conn, PORTAL_BUS, req_path, REQUEST_IFACE)
        .await
        .map_err(|e| format!("request proxy: {e}"))?;
    let mut stream = req_proxy
        .receive_signal("Response")
        .await
        .map_err(|e| format!("subscribe Response signal: {e}"))?;

    let _returned_path = call().await?;

    let msg = stream
        .next()
        .await
        .ok_or_else(|| "portal Response stream ended unexpectedly".to_string())?;
    let (code, results): (u32, HashMap<String, OwnedVariant>) = msg
        .body()
        .deserialize()
        .map_err(|e| format!("decode portal Response: {e}"))?;
    Ok((code, results))
}

fn variant_str(v: &OwnedVariant) -> Option<String> {
    v.downcast_ref::<zbus::Str<'_>>()
        .ok()
        .map(|s| s.as_str().to_string())
        .or_else(|| v.downcast_ref::<String>().ok())
}

/// Spawn a background thread running the `org.freedesktop.portal.GlobalShortcuts`
/// listener so Wayland global hotkeys trigger daemon commands directly.
pub fn spawn_global_shortcuts(cfg: ShortcutsConfig, cmd_tx: Sender<Cmd>) {
    if !cfg.enabled {
        return;
    }
    let _ = thread::Builder::new()
        .name("tinyasr-shortcuts".into())
        .spawn(move || {
            if let Err(e) = zruntime::block_on(run_global_shortcuts(cfg, cmd_tx)) {
                eprintln!("portal(GlobalShortcuts): {e}");
            }
        });
}

async fn register_app_id(conn: &Connection) -> Result<(), String> {
    let reg = Proxy::new(conn, PORTAL_BUS, PORTAL_PATH, REGISTRY_IFACE)
        .await
        .map_err(|e| format!("Registry proxy: {e}"))?;
    let opts: HashMap<&str, Variant<'_>> = HashMap::new();
    match reg.call::<_, _, ()>("Register", &(APP_ID, opts)).await {
        Ok(()) => Ok(()),
        // Already registered on this bus connection is fine.
        Err(e) if e.to_string().contains("AlreadyExists") || e.to_string().contains("already") => {
            Ok(())
        }
        Err(e) => Err(format!("Registry.Register({APP_ID}): {e}")),
    }
}

async fn run_global_shortcuts(cfg: ShortcutsConfig, cmd_tx: Sender<Cmd>) -> Result<(), String> {
    let conn = Connection::session()
        .await
        .map_err(|e| format!("session bus: {e}"))?;
    register_app_id(&conn).await?;
    let gs = Proxy::new(&conn, PORTAL_BUS, PORTAL_PATH, GS_IFACE)
        .await
        .map_err(|e| format!("GlobalShortcuts proxy: {e}"))?;

    let create_tok = next_token("gs_create");
    let sess_tok = next_token("gs_sess");
    let mut create_opts: HashMap<&str, Variant<'_>> = HashMap::new();
    create_opts.insert("handle_token", Variant::from(create_tok.as_str()));
    create_opts.insert("session_handle_token", Variant::from(sess_tok.as_str()));

    let (code, results) = wait_portal_response(&conn, &create_tok, || async {
        gs.call::<_, _, OwnedObjectPath>("CreateSession", &(create_opts,))
            .await
            .map_err(|e| format!("CreateSession: {e}"))
    })
    .await?;
    if code != 0 {
        return Err(format!("CreateSession denied (code={code})"));
    }

    let session_handle_str = results
        .get("session_handle")
        .and_then(variant_str)
        .ok_or_else(|| "CreateSession response missing session_handle".to_string())?;
    let session_path = OwnedObjectPath::try_from(session_handle_str.as_str())
        .map_err(|e| format!("invalid session_handle: {e}"))?;

    let mut shortcuts: Vec<(&str, HashMap<&str, Variant<'_>>)> = Vec::new();
    if !cfg.toggle.trim().is_empty() {
        let mut opts = HashMap::new();
        opts.insert("description", Variant::from("Start or stop dictation"));
        opts.insert("preferred_trigger", Variant::from(cfg.toggle.trim()));
        shortcuts.push(("toggle", opts));
    }
    if !cfg.toggle_llm.trim().is_empty() {
        let mut opts = HashMap::new();
        opts.insert(
            "description",
            Variant::from("Start or stop dictation with LLM cleanup"),
        );
        opts.insert("preferred_trigger", Variant::from(cfg.toggle_llm.trim()));
        shortcuts.push(("toggle_llm", opts));
    }
    if !cfg.cancel.trim().is_empty() {
        let mut opts = HashMap::new();
        opts.insert("description", Variant::from("Cancel active dictation"));
        opts.insert("preferred_trigger", Variant::from(cfg.cancel.trim()));
        shortcuts.push(("cancel", opts));
    }
    if shortcuts.is_empty() {
        return Ok(());
    }

    let mut activated = gs
        .receive_signal("Activated")
        .await
        .map_err(|e| format!("subscribe Activated: {e}"))?;

    let bind_tok = next_token("gs_bind");
    let mut bind_opts: HashMap<&str, Variant<'_>> = HashMap::new();
    bind_opts.insert("handle_token", Variant::from(bind_tok.as_str()));

    let (bind_code, _) = wait_portal_response(&conn, &bind_tok, || async {
        gs.call::<_, _, OwnedObjectPath>(
            "BindShortcuts",
            &(session_path.clone(), shortcuts, "", bind_opts),
        )
        .await
        .map_err(|e| format!("BindShortcuts: {e}"))
    })
    .await?;
    if bind_code != 0 {
        return Err(format!("BindShortcuts denied (code={bind_code})"));
    }

    eprintln!("portal(GlobalShortcuts): bound shortcuts successfully");

    while let Some(msg) = activated.next().await {
        let Ok((msg_sess, shortcut_id, _ts, _opts)): Result<
            (OwnedObjectPath, String, u64, HashMap<String, OwnedVariant>),
            _,
        > = msg.body().deserialize() else {
            continue;
        };
        if msg_sess != session_path {
            continue;
        }
        match shortcut_id.as_str() {
            "toggle" => {
                let _ = cmd_tx.send(Cmd::Toggle);
            }
            "toggle_llm" => {
                let _ = cmd_tx.send(Cmd::ToggleLlm);
            }
            "cancel" => {
                let _ = cmd_tx.send(Cmd::Cancel);
            }
            _ => {}
        }
    }

    Ok(())
}

/// Manages a reusable `org.freedesktop.portal.RemoteDesktop` session for
/// injecting paste keystrokes (Ctrl+Shift+V / Ctrl+V) on KDE Wayland without
/// needing `ydotool` or `/dev/uinput` permissions.
pub struct RemotePaste {
    session: Option<OwnedObjectPath>,
}

impl RemotePaste {
    pub fn new() -> Self {
        Self { session: None }
    }

    pub fn send_paste(&mut self, method: PasteMethod) -> Result<(), String> {
        if method == PasteMethod::None {
            return Ok(());
        }
        match zruntime::block_on(self.send_paste_inner(method)) {
            Ok(()) => Ok(()),
            Err(first_err) => {
                // Portal sessions can expire after suspend/logout; drop and retry once.
                self.session = None;
                zruntime::block_on(self.send_paste_inner(method))
                    .map_err(|e| format!("{first_err}; retry failed: {e}"))
            }
        }
    }

    async fn ensure_session(&mut self) -> Result<(Connection, OwnedObjectPath), String> {
        let conn = Connection::session()
            .await
            .map_err(|e| format!("session bus: {e}"))?;
        if let Some(sess) = &self.session {
            return Ok((conn, sess.clone()));
        }
        if let Err(e) = register_app_id(&conn).await {
            eprintln!("portal(RemoteDesktop): {e}");
        }

        let rd = Proxy::new(&conn, PORTAL_BUS, PORTAL_PATH, RD_IFACE)
            .await
            .map_err(|e| format!("RemoteDesktop proxy: {e}"))?;

        let create_tok = next_token("rd_create");
        let sess_tok = next_token("rd_sess");
        let mut create_opts: HashMap<&str, Variant<'_>> = HashMap::new();
        create_opts.insert("handle_token", Variant::from(create_tok.as_str()));
        create_opts.insert("session_handle_token", Variant::from(sess_tok.as_str()));

        let (code, results) = wait_portal_response(&conn, &create_tok, || async {
            rd.call::<_, _, OwnedObjectPath>("CreateSession", &(create_opts,))
                .await
                .map_err(|e| format!("CreateSession: {e}"))
        })
        .await?;
        if code != 0 {
            return Err(format!("CreateSession denied (code={code})"));
        }
        let session_str = results
            .get("session_handle")
            .and_then(variant_str)
            .ok_or_else(|| "RemoteDesktop CreateSession missing session_handle".to_string())?;
        let sess = OwnedObjectPath::try_from(session_str.as_str())
            .map_err(|e| format!("invalid session_handle: {e}"))?;

        let mut state = State::load();
        let select_tok = next_token("rd_select");
        let mut select_opts: HashMap<&str, Variant<'_>> = HashMap::new();
        select_opts.insert("handle_token", Variant::from(select_tok.as_str()));
        // 1 = keyboard only
        select_opts.insert("types", Variant::from(1u32));
        // 2 = persist until explicitly revoked
        select_opts.insert("persist_mode", Variant::from(2u32));
        if let Some(tok) = state.remote_desktop_restore_token.as_deref() {
            if !tok.is_empty() {
                select_opts.insert("restore_token", Variant::from(tok));
            }
        }

        let (sel_code, _) = wait_portal_response(&conn, &select_tok, || async {
            rd.call::<_, _, OwnedObjectPath>("SelectDevices", &(sess.clone(), select_opts))
                .await
                .map_err(|e| format!("SelectDevices: {e}"))
        })
        .await?;
        if sel_code != 0 {
            return Err(format!("SelectDevices denied (code={sel_code})"));
        }

        let start_tok = next_token("rd_start");
        let mut start_opts: HashMap<&str, Variant<'_>> = HashMap::new();
        start_opts.insert("handle_token", Variant::from(start_tok.as_str()));

        let (start_code, start_results) = wait_portal_response(&conn, &start_tok, || async {
            rd.call::<_, _, OwnedObjectPath>("Start", &(sess.clone(), "", start_opts))
                .await
                .map_err(|e| format!("Start: {e}"))
        })
        .await?;
        if start_code != 0 {
            return Err(format!("RemoteDesktop Start denied (code={start_code})"));
        }

        if let Some(new_tok) = start_results.get("restore_token").and_then(variant_str) {
            if !new_tok.is_empty() && state.remote_desktop_restore_token.as_deref() != Some(&new_tok)
            {
                state.remote_desktop_restore_token = Some(new_tok);
                if let Err(e) = state.save() {
                    eprintln!("portal(RemoteDesktop): failed to save restore_token: {e}");
                }
            }
        }

        self.session = Some(sess.clone());
        Ok((conn, sess))
    }

    async fn send_paste_inner(&mut self, method: PasteMethod) -> Result<(), String> {
        let (conn, sess) = self.ensure_session().await?;
        let rd = Proxy::new(&conn, PORTAL_BUS, PORTAL_PATH, RD_IFACE)
            .await
            .map_err(|e| format!("RemoteDesktop proxy: {e}"))?;

        let keys: &[i32] = match method {
            PasteMethod::CtrlShiftV => &[KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_V],
            PasteMethod::CtrlV => &[KEY_LEFTCTRL, KEY_V],
            PasteMethod::None => return Ok(()),
        };

        let empty: HashMap<&str, Variant<'_>> = HashMap::new();
        let mut pressed: Vec<i32> = Vec::with_capacity(keys.len());
        let mut first_err: Option<String> = None;

        for &code in keys {
            if let Err(e) = rd
                .call::<_, _, ()>("NotifyKeyboardKeycode", &(sess.clone(), &empty, code, 1u32))
                .await
            {
                first_err = Some(format!("key down {code}: {e}"));
                break;
            }
            pressed.push(code);
            thread::sleep(Duration::from_millis(8));
        }

        for &code in pressed.iter().rev() {
            let _ = rd
                .call::<_, _, ()>("NotifyKeyboardKeycode", &(sess.clone(), &empty, code, 0u32))
                .await;
            thread::sleep(Duration::from_millis(5));
        }

        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

pub fn notify(summary: &str, body: &str) {
    let summary = summary.to_string();
    let body = body.to_string();
    let _ = thread::Builder::new()
        .name("tinyasr-notify".into())
        .spawn(move || {
            let _ = zruntime::block_on(async move {
                let conn = Connection::session().await?;
                let proxy = Proxy::new(&conn, NOTIFY_BUS, NOTIFY_PATH, NOTIFY_IFACE).await?;
                let actions: Vec<&str> = Vec::new();
                let hints: HashMap<&str, Variant<'_>> = HashMap::new();
                let _id: u32 = proxy
                    .call(
                        "Notify",
                        &(
                            "tinyasr-dictate",
                            0u32,
                            "audio-input-microphone",
                            summary.as_str(),
                            body.as_str(),
                            actions,
                            hints,
                            3000i32,
                        ),
                    )
                    .await?;
                Ok::<(), zbus::Error>(())
            });
        });
}
