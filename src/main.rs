// Release builds on Windows run without a console window; the tray icon is the UI.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod game;
mod prompts;
#[cfg(windows)]
mod windows;

use axum::{
    Router,
    extract::{
        Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::header,
    response::{Html, IntoResponse},
    routing::get,
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

struct AppState {
    game: Mutex<game::Game>,
    /// Bumped after every state change; each socket re-sends its view.
    version: watch::Sender<u64>,
    join_url: String,
}

impl AppState {
    fn changed(&self) {
        self.version.send_modify(|v| *v += 1);
    }
}

/// Where the server listens and saves, read from the environment.
pub struct Config {
    pub port: u16,
    pub ip: String,
    pub save_path: PathBuf,
}

impl Config {
    fn from_env() -> Self {
        let port = std::env::var("PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(4000);
        let ip = local_ip_address::local_ip()
            .map(|i| i.to_string())
            .unwrap_or_else(|_| "localhost".into());
        let save_path = PathBuf::from(
            std::env::var("SAVE_FILE").unwrap_or_else(|_| "couch-libs-save.json".into()),
        );
        Config { port, ip, save_path }
    }
    pub fn table_url(&self) -> String {
        format!("http://{}:{}/", self.ip, self.port)
    }
    pub fn join_url(&self) -> String {
        format!("http://{}:{}/play", self.ip, self.port)
    }
}

fn main() {
    let cfg = Config::from_env();
    #[cfg(windows)]
    windows::run(cfg);
    #[cfg(not(windows))]
    {
        let rt = tokio::runtime::Runtime::new().expect("failed to start the async runtime");
        if let Err(e) = rt.block_on(serve(cfg, shutdown_signal(), || {})) {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

/// Run the game server until `shutdown` resolves, then save. `on_ready` runs
/// once the port is bound.
pub async fn serve(
    cfg: Config,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
    on_ready: impl FnOnce(),
) -> Result<(), String> {
    let Config { port, ref ip, ref save_path } = cfg;
    let save_path = save_path.clone();
    let join_url = cfg.join_url();
    let game = load_game(&save_path);

    let state = Arc::new(AppState {
        game: Mutex::new(game),
        version: watch::channel(0).0,
        join_url: join_url.clone(),
    });

    tokio::spawn(autosave(state.clone(), save_path.clone()));
    tokio::spawn(timers(state.clone()));

    let app = Router::new()
        .route("/", get(|| async { Html(include_str!("../static/table.html")) }))
        .route("/play", get(|| async { Html(include_str!("../static/play.html")) }))
        .route("/common.js", get(|| async {
            ([(header::CONTENT_TYPE, "text/javascript")], include_str!("../static/common.js"))
        }))
        .route("/style.css", get(|| async {
            ([(header::CONTENT_TYPE, "text/css")], include_str!("../static/style.css"))
        }))
        .route("/lexend.ttf", get(|| async {
            (
                [(header::CONTENT_TYPE, "font/ttf"), (header::CACHE_CONTROL, "public, max-age=604800")],
                include_bytes!("../static/lexend.ttf").as_slice(),
            )
        }))
        .route("/favicon.ico", get(|| async {
            (
                [(header::CONTENT_TYPE, "image/x-icon"), (header::CACHE_CONTROL, "public, max-age=604800")],
                include_bytes!("../assets/couch-libs.ico").as_slice(),
            )
        }))
        .route("/qr.svg", get(qr))
        .route("/info", get(info))
        .route("/ws", get(ws_handler))
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port))
        .await
        .map_err(|e| format!("Couldn't use port {port}: {e}. Is Couch Libs already running?"))?;
    println!("Couch Libs is running.");
    println!("  Table (TV/tablet): http://{ip}:{port}/");
    println!("  Players join at:   {join_url}");
    println!("  Saving to:         {}", save_path.display());
    on_ready();
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
        .map_err(|e| format!("Server error: {e}"))?;

    // Final save so nothing from the last second is lost.
    let json = serde_json::to_string(&*state.game.lock().unwrap()).unwrap();
    match write_save(&save_path, &json) {
        Ok(()) => println!("Game saved. Run again to pick up where you left off."),
        Err(e) => eprintln!("Couldn't save the game: {e}"),
    }
    Ok(())
}

/// Resume the saved game if there is one; otherwise start fresh.
fn load_game(path: &Path) -> game::Game {
    let Ok(text) = std::fs::read_to_string(path) else {
        return game::Game::new();
    };
    match serde_json::from_str::<game::Game>(&text) {
        Ok(mut g) => {
            println!("Resumed saved game from {}", path.display());
            g.resume_after_load(now_ms());
            g
        }
        Err(e) => {
            // Keep the unreadable file instead of overwriting it.
            let bad = path.with_extension("json.bad");
            let _ = std::fs::rename(path, &bad);
            eprintln!("Couldn't read {} ({e}); moved it to {} and started fresh.", path.display(), bad.display());
            game::Game::new()
        }
    }
}

/// Write to a temp file then rename, so a crash mid-write can't corrupt the save.
fn write_save(path: &Path, json: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)
}

/// Save shortly after every state change.
async fn autosave(st: Arc<AppState>, path: PathBuf) {
    let mut version = st.version.subscribe();
    let mut last = String::new();
    while version.changed().await.is_ok() {
        // Let bursts of changes settle into one write.
        tokio::time::sleep(Duration::from_millis(250)).await;
        version.borrow_and_update();
        let json = serde_json::to_string(&*st.game.lock().unwrap()).unwrap();
        if json == last {
            continue; // e.g. a phone connecting: nothing saved changed
        }
        let (p, j) = (path.clone(), json.clone());
        match tokio::task::spawn_blocking(move || write_save(&p, &j)).await {
            Ok(Ok(())) => last = json,
            Ok(Err(e)) => eprintln!("Autosave failed: {e}"),
            Err(e) => eprintln!("Autosave task failed: {e}"),
        }
    }
}

/// Milliseconds since the Unix epoch.
fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Run out timers and move the game on when everyone's done.
async fn timers(st: Arc<AppState>) {
    let mut every = tokio::time::interval(Duration::from_millis(200));
    loop {
        every.tick().await;
        if st.game.lock().unwrap().tick(now_ms()) {
            st.changed();
        }
    }
}

async fn qr(State(st): State<Arc<AppState>>) -> impl IntoResponse {
    let svg = qrcode::QrCode::new(st.join_url.as_bytes())
        .map(|c| {
            c.render::<qrcode::render::svg::Color>()
                .min_dimensions(256, 256)
                .build()
        })
        .unwrap_or_default();
    ([(header::CONTENT_TYPE, "image/svg+xml")], svg)
}

async fn info(State(st): State<Arc<AppState>>) -> impl IntoResponse {
    axum::Json(json!({ "join_url": st.join_url }))
}

#[derive(Deserialize)]
struct WsQuery {
    token: Option<String>,
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    Query(q): Query<WsQuery>,
    State(st): State<Arc<AppState>>,
) -> impl IntoResponse {
    let token = q.token.filter(|t| !t.is_empty());
    ws.on_upgrade(move |socket| handle_socket(socket, token, st))
}

async fn handle_socket(socket: WebSocket, token: Option<String>, st: Arc<AppState>) {
    let (mut sink, mut stream) = socket.split();
    let mut version = st.version.subscribe();

    if let Some(t) = &token {
        st.game.lock().unwrap().set_online(t, 1);
        st.changed();
    }

    let view = |st: &AppState| st.game.lock().unwrap().view(token.as_deref(), now_ms()).to_string();

    if sink.send(Message::Text(view(&st).into())).await.is_ok() {
        loop {
            tokio::select! {
                incoming = stream.next() => match incoming {
                    Some(Ok(Message::Text(text))) => {
                        let result = match serde_json::from_str::<game::Action>(&text) {
                            Ok(action) => st.game.lock().unwrap().apply(token.as_deref(), action, now_ms()),
                            Err(e) => Err(format!("Bad message: {e}")),
                        };
                        match result {
                            Ok(()) => st.changed(),
                            Err(message) => {
                                let msg = json!({ "type": "error", "message": message });
                                if sink.send(Message::Text(msg.to_string().into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => {}
                },
                changed = version.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    version.borrow_and_update();
                    if sink.send(Message::Text(view(&st).into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    }

    if let Some(t) = &token {
        st.game.lock().unwrap().set_online(t, -1);
        st.changed();
    }
}

/// Ctrl-C (and SIGTERM on Unix).
pub async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to listen for SIGTERM");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        // With no console (Windows tray build) this can fail; then just wait
        // for the tray's Quit instead of shutting down straight away.
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}
