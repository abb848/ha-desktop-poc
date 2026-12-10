//! End-to-end: runs the real engine binary in its own profile and talks to it over IPC.

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use ipc::{BoxStream, EngineToUi, FrameReader, FrameWriter, PROTOCOL_VERSION, Role, SettingsPatch, UiToEngine};
use tokio::io::{ReadHalf, WriteHalf};

const EXE: &str = env!("CARGO_BIN_EXE_ha-desktop-poc");

type Reader = FrameReader<ReadHalf<BoxStream>>;
type Writer = FrameWriter<WriteHalf<BoxStream>>;

struct Engine(Child);

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(profile: &str) -> Engine {
    let child = Command::new(EXE)
        .arg("--background")
        .env(ipc::PROFILE_ENV, profile)
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    Engine(child)
}

async fn connect_as(role: Role) -> (Reader, Writer) {
    let mut last = None;
    for _ in 0..100 {
        match ipc::connect().await {
            Ok(s) => {
                let (r, mut w) = ipc::split(s);
                let hello = UiToEngine::Hello { role, protocol_version: PROTOCOL_VERSION, pid: std::process::id() };
                w.send(&hello).await.unwrap();
                return (r, w);
            }
            Err(e) => last = Some(e),
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("engine not reachable: {last:?}");
}

async fn next(r: &mut Reader) -> EngineToUi {
    tokio::time::timeout(Duration::from_secs(5), r.recv::<EngineToUi>())
        .await
        .expect("timed out waiting for engine")
        .unwrap()
        .expect("engine closed the connection")
}

async fn next_state(r: &mut Reader) -> ipc::AppState {
    match next(r).await {
        EngineToUi::State(s) => s,
        other => panic!("expected state, got {other:?}"),
    }
}

/// Skips state updates until one matches.
async fn state_where(r: &mut Reader, pred: impl Fn(&ipc::AppState) -> bool) -> ipc::AppState {
    for _ in 0..10 {
        let s = next_state(r).await;
        if pred(&s) {
            return s;
        }
    }
    panic!("expected state not received");
}

#[tokio::test(flavor = "multi_thread")]
async fn ui_session_settings_modules_and_quit() {
    let profile = format!("itest{}", std::process::id());
    // SAFETY: this is the only test in this binary, nothing else reads the environment.
    unsafe { std::env::set_var(ipc::PROFILE_ENV, &profile) };
    let mut engine = start(&profile);

    let (mut r, mut w) = connect_as(Role::Ui).await;
    assert!(matches!(next(&mut r).await, EngineToUi::Welcome { .. }));
    let first = next_state(&mut r).await;
    assert!(first.modules.iter().any(|m| m.id == "notifications" && m.enabled));

    // Only one ui process may be connected.
    let (mut r2, _w2) = connect_as(Role::Ui).await;
    assert!(matches!(next(&mut r2).await, EngineToUi::Rejected { .. }));

    // HTTPS is rejected and nothing changes.
    let patch = SettingsPatch { ha_url: Some("https://ha.example".into()), ..Default::default() };
    w.send(&UiToEngine::UpdateSettings { patch }).await.unwrap();
    let EngineToUi::Error { message, .. } = next(&mut r).await else { panic!("expected error") };
    assert!(message.contains("HTTPS"));
    assert_eq!(next_state(&mut r).await.settings.ha_url, None);

    let patch = SettingsPatch { ha_url: Some("http://192.168.2.181/".into()), ..Default::default() };
    w.send(&UiToEngine::UpdateSettings { patch }).await.unwrap();
    let s = state_where(&mut r, |s| s.ha.status == ipc::HaStatus::SignedOut).await;
    assert_eq!(s.settings.ha_url.as_deref(), Some("http://192.168.2.181"));
    assert_eq!(s.ha.status, ipc::HaStatus::SignedOut);

    w.send(&UiToEngine::SetModuleEnabled { id: "ha-ui".into(), enabled: false }).await.unwrap();
    state_where(&mut r, |s| !s.modules.iter().find(|m| m.id == "ha-ui").unwrap().enabled).await;

    // Pausing notifications is saved; a local test notification is not shown while paused.
    w.send(&UiToEngine::PauseNotifications { pause: ipc::PauseChoice::UntilResumed }).await.unwrap();
    state_where(&mut r, |s| s.notifications.paused.is_some()).await;
    w.send(&UiToEngine::TestNotification).await.unwrap();
    let s = state_where(&mut r, |s| !s.notifications.recent.is_empty()).await;
    assert_eq!(s.notifications.recent[0].outcome, "paused");

    // A second launch reaches the running engine (single instance); --quit stops it.
    let status = Command::new(EXE).arg("--quit").env(ipc::PROFILE_ENV, &profile).stderr(Stdio::null()).status().unwrap();
    assert!(status.success());
    loop {
        match next(&mut r).await {
            EngineToUi::Shutdown => break,
            EngineToUi::State(_) => continue,
            other => panic!("expected shutdown, got {other:?}"),
        }
    }
    let exited = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(50));
        engine.0.try_wait().unwrap().is_some()
    });
    assert!(exited, "engine should exit after quit");

    // Settings and the client id survive a restart.
    let _engine = start(&profile);
    let (mut r, _w) = connect_as(Role::Ui).await;
    next(&mut r).await;
    let s = next_state(&mut r).await;
    assert_eq!(s.settings.ha_url.as_deref(), Some("http://192.168.2.181"));
    assert_eq!(s.settings.client_id, first.settings.client_id);
    assert!(!s.modules.iter().find(|m| m.id == "ha-ui").unwrap().enabled);
    drop(_engine);

    let app = format!("HA Desktop POC ({profile})");
    if let Some(dirs) = directories::ProjectDirs::from("io.github", "abb848", &app) {
        let _ = std::fs::remove_dir_all(dirs.config_dir().parent().unwrap());
        let _ = std::fs::remove_dir_all(dirs.data_local_dir().parent().unwrap());
    }
}
