#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

// mod menu;
mod slots;
mod vault;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use slots::{SlotIndex, SlotMeta, SlotsStore};
use tauri::{
    image::Image,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    webview::{NewWindowResponse, WebviewWindowBuilder},
    AppHandle, Manager, RunEvent, State, WebviewUrl, WindowEvent,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use tauri_plugin_opener::OpenerExt;
use zeroize::Zeroizing;

#[cfg(feature = "updater")]
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
#[cfg(feature = "updater")]
use tauri_plugin_updater::UpdaterExt;

const LOCALHOST_PORT: u16 = 44548;
const LOCK_WINDOW_LABEL: &str = "lock";
const MAIN_WINDOW_LABEL: &str = "main";
const TRAY_ID: &str = "cinny-tray";
const DEFAULT_AUTO_LOCK_SECONDS: u64 = 300;

const PHASE_UNINITIALIZED: u8 = 0;
const PHASE_LOCKED: u8 = 1;
const PHASE_LOCKING: u8 = 2;
const PHASE_UNLOCKED: u8 = 3;
const PHASE_SYNCING: u8 = 4;

const TRAY_ICON: &[u8] = include_bytes!("../icons/tray.png");
const TRAY_ICON_SYNCING: &[u8] = include_bytes!("../icons/tray-syncing.png");
const TRAY_ICON_UNREAD: &[u8] = include_bytes!("../icons/tray-unread.png");

#[derive(Clone)]
struct VaultPaths {
    root: PathBuf,
    profile: PathBuf,
}

impl VaultPaths {
    fn new(root: PathBuf) -> Self {
        Self {
            profile: root.join(vault::PROFILE_DIR_NAME),
            root,
        }
    }
}

struct ActiveSlot {
    id: String,
    key: Zeroizing<[u8; 32]>,
    header: vault::VaultHeader,
    is_admin: bool,
}

struct ActiveSnapshot {
    id: String,
    key: Zeroizing<[u8; 32]>,
    header: vault::VaultHeader,
}

struct VaultState {
    paths: VaultPaths,
    store: SlotsStore,
    phase: AtomicU8,
    active: Mutex<Option<ActiveSlot>>,
    lock_profile: Mutex<Option<PathBuf>>,
    has_unread: AtomicBool,
    quitting: AtomicBool,
    exit_after_lock: AtomicBool,
    sync_generation: AtomicU64,
}

impl VaultState {
    fn new(paths: VaultPaths, phase: u8) -> Self {
        let store = SlotsStore::new(&paths.root);
        Self {
            paths,
            store,
            phase: AtomicU8::new(phase),
            active: Mutex::new(None),
            lock_profile: Mutex::new(None),
            has_unread: AtomicBool::new(false),
            quitting: AtomicBool::new(false),
            exit_after_lock: AtomicBool::new(false),
            sync_generation: AtomicU64::new(0),
        }
    }

    fn phase(&self) -> u8 {
        self.phase.load(Ordering::SeqCst)
    }

    fn set_phase(&self, phase: u8) {
        self.phase.store(phase, Ordering::SeqCst);
    }

    fn active_snapshot(&self) -> Option<ActiveSnapshot> {
        self.active.lock().unwrap().as_ref().map(|slot| ActiveSnapshot {
            id: slot.id.clone(),
            key: Zeroizing::new(*slot.key),
            header: slot.header,
        })
    }

    fn clear_active(&self) {
        *self.active.lock().unwrap() = None;
    }

    fn admin_snapshot(&self) -> Result<ActiveSnapshot, String> {
        if self.phase() != PHASE_UNLOCKED {
            return Err("Vault is locked.".to_string());
        }
        let guard = self.active.lock().unwrap();
        match guard.as_ref() {
            Some(slot) if slot.is_admin => Ok(ActiveSnapshot {
                id: slot.id.clone(),
                key: Zeroizing::new(*slot.key),
                header: slot.header,
            }),
            _ => Err("Not authorized.".to_string()),
        }
    }
}

#[derive(serde::Serialize)]
struct VaultStatus {
    initialized: bool,
    state: &'static str,
}

fn phase_name(phase: u8) -> &'static str {
    match phase {
        PHASE_UNINITIALIZED => "uninitialized",
        PHASE_LOCKED => "locked",
        PHASE_LOCKING => "locking",
        PHASE_UNLOCKED => "unlocked",
        PHASE_SYNCING => "syncing",
        _ => "locked",
    }
}

fn tray_icon_image(syncing: bool, unread: bool) -> Image<'static> {
    let bytes = if syncing {
        TRAY_ICON_SYNCING
    } else if unread {
        TRAY_ICON_UNREAD
    } else {
        TRAY_ICON
    };
    Image::from_bytes(bytes).expect("invalid embedded tray icon")
}

fn update_tray_icon(app: &AppHandle) {
    let vault = app.state::<Arc<VaultState>>().inner().clone();
    let phase = vault.phase();
    let syncing = phase == PHASE_SYNCING;
    let unread = phase == PHASE_UNLOCKED && vault.has_unread.load(Ordering::SeqCst);
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_icon(Some(tray_icon_image(syncing, unread)));
    }
}

fn setup_tray(app: &AppHandle) -> Result<(), String> {
    let open = MenuItem::with_id(app, "tray-open", "Open", true, None::<&str>)
        .map_err(|e| format!("Failed to create tray menu: {e}"))?;
    let quit = MenuItem::with_id(app, "tray-quit", "Quit", true, None::<&str>)
        .map_err(|e| format!("Failed to create tray menu: {e}"))?;
    let menu = Menu::with_items(app, &[&open, &quit])
        .map_err(|e| format!("Failed to create tray menu: {e}"))?;

    TrayIconBuilder::with_id(TRAY_ID)
        .icon(tray_icon_image(false, false))
        .tooltip("Cinny")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "tray-open" => tray_open(app),
            "tray-quit" => request_quit(app.clone()),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                tray_open(tray.app_handle());
            }
        })
        .build(app)
        .map_err(|e| format!("Failed to create tray icon: {e}"))?;
    Ok(())
}

fn show_lock_window(app: &AppHandle, vault: &VaultState) -> Result<(), String> {
    if let Some(existing) = app.get_webview_window(LOCK_WINDOW_LABEL) {
        let _ = existing.show();
        let _ = existing.unminimize();
        let _ = existing.set_focus();
        return Ok(());
    }

    let lock_profile = vault
        .paths
        .root
        .join(format!(
            "{}-{}-{}",
            vault::LOCK_PROFILE_DIR_NAME,
            std::process::id(),
            vault::generate_id()
        ));
    let _ = std::fs::create_dir_all(&lock_profile);

    WebviewWindowBuilder::new(app, LOCK_WINDOW_LABEL, WebviewUrl::App("lock.html".into()))
        .title("Cinny")
        .inner_size(420.0, 460.0)
        .min_inner_size(380.0, 420.0)
        .resizable(false)
        .maximizable(false)
        .center()
        .focused(true)
        .incognito(true)
        .data_directory(lock_profile.clone())
        .build()
        .map_err(|e| format!("Failed to create lock window: {e}"))?;
    *vault.lock_profile.lock().unwrap() = Some(lock_profile);
    Ok(())
}

fn close_lock_window_and_cleanup(app: &AppHandle, vault: &VaultState) {
    if let Some(lock_window) = app.get_webview_window(LOCK_WINDOW_LABEL) {
        let _ = lock_window.destroy();
    }
    let old_profile = vault.lock_profile.lock().unwrap().take();
    if let Some(path) = old_profile {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let _ = vault::wipe_dir_with_retry(&path, 10);
        });
    }
}

fn create_main_window(app: &AppHandle, paths: &VaultPaths) -> Result<(), String> {
    if let Some(existing) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let _ = existing.destroy();
    }

    let window_url = if tauri::is_dev() {
        WebviewUrl::App(Default::default())
    } else {
        let url = format!("http://localhost:{}", LOCALHOST_PORT)
            .parse()
            .map_err(|e| format!("Invalid localhost URL: {e}"))?;
        WebviewUrl::External(url)
    };

    let app_handle = app.clone();
    let builder = WebviewWindowBuilder::new(app, MAIN_WINDOW_LABEL, window_url)
        .title("Cinny")
        .inner_size(1200.0, 800.0)
        .min_inner_size(800.0, 560.0)
        .data_directory(paths.profile.clone())
        .disable_drag_drop_handler()
        .initialization_script(include_str!("../main_injected.js"))
        .on_new_window(move |url, _features| {
            let _ = app_handle.opener().open_url(url.as_str(), None::<&str>);
            NewWindowResponse::Deny
        });

    #[cfg(target_os = "macos")]
    let builder = builder.title_bar_style(tauri::TitleBarStyle::Transparent);

    builder
        .build()
        .map_err(|e| format!("Failed to create main window: {e}"))?;
    Ok(())
}

fn tray_open(app: &AppHandle) {
    let vault = app.state::<Arc<VaultState>>().inner().clone();
    if vault.quitting.load(Ordering::SeqCst) || vault.exit_after_lock.load(Ordering::SeqCst) {
        return;
    }
    match vault.phase() {
        PHASE_UNLOCKED => {
            if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
                let _ = window.show();
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }
        PHASE_LOCKED | PHASE_UNINITIALIZED => {
            if let Err(err) = show_lock_window(app, &vault) {
                eprintln!("{err}");
            }
        }
        _ => {}
    }
}

fn request_quit(app: AppHandle) {
    let vault = app.state::<Arc<VaultState>>().inner().clone();
    match vault.phase() {
        PHASE_UNLOCKED | PHASE_SYNCING => request_lock(app, true),
        _ => {
            vault.quitting.store(true, Ordering::SeqCst);
            app.exit(0);
        }
    }
}

fn close_main_to_tray(app: AppHandle) {
    let vault = app.state::<Arc<VaultState>>().inner().clone();
    if vault
        .phase
        .compare_exchange(
            PHASE_UNLOCKED,
            PHASE_SYNCING,
            Ordering::SeqCst,
            Ordering::SeqCst,
        )
        .is_err()
    {
        return;
    }
    let generation = vault.sync_generation.fetch_add(1, Ordering::SeqCst) + 1;

    if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let _ = window.hide();
        let _ = window.eval("window.dispatchEvent(new Event('cinny-vault-sync-start'))");
    }
    update_tray_icon(&app);

    let app_fallback = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(8000));
        let vault = app_fallback
            .state::<Arc<VaultState>>()
            .inner()
            .clone();
        if vault.phase() == PHASE_SYNCING
            && vault.sync_generation.load(Ordering::SeqCst) == generation
        {
            request_lock(app_fallback, false);
        }
    });
}

fn handle_lock_shortcut(app: &AppHandle) {
    let vault = app.state::<Arc<VaultState>>().inner().clone();
    if vault.exit_after_lock.load(Ordering::SeqCst) {
        return;
    }
    match vault.phase() {
        PHASE_UNLOCKED | PHASE_SYNCING => request_lock(app.clone(), false),
        PHASE_LOCKED | PHASE_UNINITIALIZED => {
            if let Err(err) = show_lock_window(app, &vault) {
                eprintln!("{err}");
            }
        }
        _ => {}
    }
}

fn handle_lock_close_shortcut(app: &AppHandle) {
    let vault = app.state::<Arc<VaultState>>().inner().clone();
    if vault.exit_after_lock.load(Ordering::SeqCst) {
        return;
    }
    match vault.phase() {
        PHASE_UNLOCKED | PHASE_SYNCING => request_lock(app.clone(), false),
        PHASE_LOCKED | PHASE_UNINITIALIZED => {
            if let Some(window) = app.get_webview_window(LOCK_WINDOW_LABEL) {
                let _ = window.hide();
            }
        }
        _ => {}
    }
}

fn handle_lock_quit_shortcut(app: &AppHandle) {
    let vault = app.state::<Arc<VaultState>>().inner().clone();
    if vault.quitting.load(Ordering::SeqCst) {
        return;
    }
    vault.exit_after_lock.store(true, Ordering::SeqCst);
    for label in [MAIN_WINDOW_LABEL, LOCK_WINDOW_LABEL] {
        if let Some(window) = app.get_webview_window(label) {
            let _ = window.hide();
        }
    }
    // Remove the tray icon immediately so it cannot be reopened while closing.
    drop(app.remove_tray_by_id(TRAY_ID));
    match vault.phase() {
        PHASE_UNLOCKED | PHASE_SYNCING => request_lock(app.clone(), true),
        PHASE_LOCKING => {
            // Existing lock operation will see exit_after_lock and exit when done.
        }
        _ => {
            vault.quitting.store(true, Ordering::SeqCst);
            app.exit(0);
        }
    }
}

fn request_lock(app: AppHandle, exit_after: bool) {
    let vault = app.state::<Arc<VaultState>>().inner().clone();
    if exit_after {
        vault.exit_after_lock.store(true, Ordering::SeqCst);
    }
    loop {
        let phase = vault.phase();
        match phase {
            PHASE_UNLOCKED | PHASE_SYNCING => {
                if vault
                    .phase
                    .compare_exchange(phase, PHASE_LOCKING, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
                {
                    vault.sync_generation.fetch_add(1, Ordering::SeqCst);
                    break;
                }
            }
            PHASE_LOCKING => return,
            PHASE_LOCKED | PHASE_UNINITIALIZED => {
                if exit_after {
                    drop(app.remove_tray_by_id(TRAY_ID));
                    vault.quitting.store(true, Ordering::SeqCst);
                    app.exit(0);
                }
                return;
            }
            _ => return,
        }
    }

    let exit_after = exit_after || vault.exit_after_lock.load(Ordering::SeqCst);
    update_tray_icon(&app);
    tauri::async_runtime::spawn(async move {
        perform_lock(app, vault, exit_after).await;
    });
}

async fn perform_lock(app: AppHandle, vault: Arc<VaultState>, exit_after: bool) {
    let snapshot = vault.active_snapshot();

    if let Some(main_window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let _ = main_window.hide();
        let _ = main_window.destroy();
    }
    std::thread::sleep(Duration::from_millis(150));

    let Some(snapshot) = snapshot else {
        vault.has_unread.store(false, Ordering::SeqCst);
        vault.set_phase(PHASE_LOCKED);
        update_tray_icon(&app);
        if exit_after || vault.exit_after_lock.load(Ordering::SeqCst) {
            vault.quitting.store(true, Ordering::SeqCst);
            app.exit(0);
        }
        return;
    };

    let vault_path = vault.store.vault_path(&snapshot.id);
    let profile = vault.paths.profile.clone();
    let lock_result = tauri::async_runtime::spawn_blocking(move || {
        vault::lock_profile_with_retry(
            &profile,
            &vault_path,
            &snapshot.key,
            &snapshot.header,
        )
    })
    .await
    .map_err(|e| format!("Lock task failed: {e}"))
    .and_then(|res| res);

    match lock_result {
        Ok(()) => {
            vault.clear_active();
            vault.has_unread.store(false, Ordering::SeqCst);
            vault.set_phase(PHASE_LOCKED);
            update_tray_icon(&app);
            if let Some(lock_window) = app.get_webview_window(LOCK_WINDOW_LABEL) {
                let _ = lock_window.hide();
            }
            if exit_after || vault.exit_after_lock.load(Ordering::SeqCst) {
                vault.quitting.store(true, Ordering::SeqCst);
                app.exit(0);
            }
        }
        Err(err) => {
            eprintln!("Failed to lock vault: {err}");
            vault.has_unread.store(false, Ordering::SeqCst);
            vault.set_phase(PHASE_UNLOCKED);
            update_tray_icon(&app);
            if exit_after || vault.exit_after_lock.load(Ordering::SeqCst) {
                vault.quitting.store(true, Ordering::SeqCst);
                app.exit(1);
            } else if let Err(window_err) = create_main_window(&app, &vault.paths) {
                eprintln!("{window_err}");
            }
        }
    }
}

fn lock_active_profile_if_needed(vault: &Arc<VaultState>) -> Result<(), String> {
    let Some(snapshot) = vault.active_snapshot() else {
        return Ok(());
    };
    let vault_path = vault.store.vault_path(&snapshot.id);
    vault::lock_profile_with_retry(
        &vault.paths.profile,
        &vault_path,
        &snapshot.key,
        &snapshot.header,
    )?;
    vault.clear_active();
    Ok(())
}

#[tauri::command]
async fn vault_status(state: State<'_, Arc<VaultState>>) -> Result<VaultStatus, String> {
    let vault = state.inner().clone();
    let initialized = !vault.store.list_ids().is_empty();
    Ok(VaultStatus {
        initialized,
        state: phase_name(vault.phase()),
    })
}

#[tauri::command]
async fn setup_vault(
    app: AppHandle,
    state: State<'_, Arc<VaultState>>,
    passphrase: String,
) -> Result<(), String> {
    let vault = state.inner().clone();
    if passphrase.is_empty() {
        return Err("Enter a passphrase.".to_string());
    }
    if !vault.store.list_ids().is_empty() {
        return Err("A vault already exists. Unlock it instead.".to_string());
    }
    if vault
        .phase
        .compare_exchange(
            PHASE_UNINITIALIZED,
            PHASE_LOCKING,
            Ordering::SeqCst,
            Ordering::SeqCst,
        )
        .is_err()
    {
        return Err("Vault is busy.".to_string());
    }

    let passphrase = Zeroizing::new(passphrase);
    let vault_task = vault.clone();
    let result = tauri::async_runtime::spawn_blocking(move || -> Result<(String, Zeroizing<[u8; 32]>, vault::VaultHeader), String> {
        std::fs::create_dir_all(&vault_task.paths.profile)
            .map_err(|e| format!("Failed to create profile directory: {e}"))?;
        vault::migrate_legacy_profile(&vault_task.paths.root, &vault_task.paths.profile)?;
        let id = vault_task.store.new_id();
        let vault_path = vault_task.store.vault_path(&id);
        let (key, header) =
            vault::create_new_vault(&vault_task.paths.profile, &vault_path, &passphrase)?;
        let slot = SlotMeta {
            id: id.clone(),
            label: "Admin".to_string(),
            is_admin: true,
        };
        let index = SlotIndex {
            slots: vec![slot],
        };
        vault_task.store.save(&key, &index)?;
        Ok((id, key, header))
    })
    .await
    .map_err(|e| format!("Setup task failed: {e}"))
    .and_then(|res| res);

    match result {
        Ok((id, key, header)) => {
            *vault.active.lock().unwrap() = Some(ActiveSlot {
                id,
                key,
                header,
                is_admin: true,
            });
            close_lock_window_and_cleanup(&app, &vault);
            std::thread::sleep(Duration::from_millis(150));
            if let Err(err) = create_main_window(&app, &vault.paths) {
                let _ = lock_active_profile_if_needed(&vault);
                vault.set_phase(PHASE_LOCKED);
                let _ = show_lock_window(&app, &vault);
                return Err(err);
            }
            vault.has_unread.store(false, Ordering::SeqCst);
            vault.set_phase(PHASE_UNLOCKED);
            update_tray_icon(&app);
            Ok(())
        }
        Err(err) => {
            vault.set_phase(PHASE_UNINITIALIZED);
            Err(err)
        }
    }
}

#[tauri::command]
async fn unlock_vault(
    app: AppHandle,
    state: State<'_, Arc<VaultState>>,
    passphrase: String,
) -> Result<(), String> {
    let vault = state.inner().clone();
    if vault.store.list_ids().is_empty() {
        return Err("No vault has been created yet.".to_string());
    }
    if vault
        .phase
        .compare_exchange(
            PHASE_LOCKED,
            PHASE_LOCKING,
            Ordering::SeqCst,
            Ordering::SeqCst,
        )
        .is_err()
    {
        return Err("Vault is busy or already unlocked.".to_string());
    }

    let passphrase = Zeroizing::new(passphrase);
    let vault_task = vault.clone();
    let result = tauri::async_runtime::spawn_blocking(move || -> Result<(String, Zeroizing<[u8; 32]>, vault::VaultHeader, bool), String> {
        let ids = vault_task.store.list_ids();
        if ids.is_empty() {
            return Err("No vault has been created yet.".to_string());
        }
        if vault_task.paths.profile.exists() {
            vault::wipe_dir_with_retry(&vault_task.paths.profile, 10)?;
        }
        let mut found = None;
        for id in &ids {
            let vault_path = vault_task.store.vault_path(id);
            if !vault_path.exists() {
                continue;
            }
            let (key, header) = match vault::derive_for_vault(&vault_path, &passphrase) {
                Ok(value) => value,
                Err(_) => continue,
            };
            match vault::verify_key(&vault_path, &key) {
                Ok(true) => {
                    found = Some((id.clone(), key, header, vault_path));
                    break;
                }
                Ok(false) => continue,
                Err(_) => continue,
            }
        }
        let Some((id, key, header, vault_path)) = found else {
            return Err("Incorrect passphrase.".to_string());
        };
        vault::decrypt_vault_with_key(&vault_path, &vault_task.paths.profile, &key)?;
        let is_admin = vault_task
            .store
            .load(&key)
            .map(|index| index.slots.iter().any(|slot| slot.id == id && slot.is_admin))
            .unwrap_or(false);
        Ok((id, key, header, is_admin))
    })
    .await
    .map_err(|e| format!("Unlock task failed: {e}"))
    .and_then(|res| res);

    match result {
        Ok((id, key, header, is_admin)) => {
            *vault.active.lock().unwrap() = Some(ActiveSlot {
                id,
                key,
                header,
                is_admin,
            });
            close_lock_window_and_cleanup(&app, &vault);
            std::thread::sleep(Duration::from_millis(150));
            if let Err(err) = create_main_window(&app, &vault.paths) {
                let _ = lock_active_profile_if_needed(&vault);
                vault.set_phase(PHASE_LOCKED);
                let _ = show_lock_window(&app, &vault);
                return Err(err);
            }
            vault.has_unread.store(false, Ordering::SeqCst);
            vault.set_phase(PHASE_UNLOCKED);
            update_tray_icon(&app);
            Ok(())
        }
        Err(err) => {
            let _ = vault::wipe_dir_with_retry(&vault.paths.profile, 5);
            vault.set_phase(PHASE_LOCKED);
            update_tray_icon(&app);
            let message = if err.contains("Incorrect passphrase") {
                "Incorrect passphrase.".to_string()
            } else {
                err
            };
            Err(message)
        }
    }
}

#[tauri::command]
async fn lock_app(app: AppHandle, state: State<'_, Arc<VaultState>>) -> Result<(), String> {
    let _ = state;
    request_lock(app, false);
    Ok(())
}

#[tauri::command]
async fn sync_complete(app: AppHandle, state: State<'_, Arc<VaultState>>) -> Result<(), String> {
    let vault = state.inner().clone();
    if vault.phase() == PHASE_SYNCING {
        vault.sync_generation.fetch_add(1, Ordering::SeqCst);
        request_lock(app, false);
    }
    Ok(())
}

#[tauri::command]
async fn set_unread(
    app: AppHandle,
    state: State<'_, Arc<VaultState>>,
    unread: bool,
) -> Result<(), String> {
    let vault = state.inner().clone();
    if vault.phase() != PHASE_UNLOCKED {
        return Ok(());
    }
    if vault.has_unread.swap(unread, Ordering::SeqCst) != unread {
        update_tray_icon(&app);
    }
    Ok(())
}

#[derive(serde::Serialize)]
struct SessionInfo {
    is_admin: bool,
    slot_id: Option<String>,
    label: Option<String>,
}

#[tauri::command]
async fn session_info(state: State<'_, Arc<VaultState>>) -> Result<SessionInfo, String> {
    let vault = state.inner().clone();
    let active = vault
        .active
        .lock()
        .unwrap()
        .as_ref()
        .map(|slot| (slot.id.clone(), slot.is_admin, Zeroizing::new(*slot.key)));
    let Some((slot_id, is_admin, key)) = active else {
        return Ok(SessionInfo {
            is_admin: false,
            slot_id: None,
            label: None,
        });
    };
    let label = if is_admin {
        vault
            .store
            .load(&key)
            .ok()
            .and_then(|index| {
                index
                    .slots
                    .into_iter()
                    .find(|slot| slot.id == slot_id)
                    .map(|slot| slot.label)
            })
    } else {
        None
    };
    Ok(SessionInfo {
        is_admin,
        slot_id: Some(slot_id),
        label,
    })
}

#[derive(serde::Serialize)]
struct AdminSlotsResponse {
    active_id: String,
    slots: Vec<SlotMeta>,
}

fn passphrase_matches_other_slot(
    store: &SlotsStore,
    exclude_id: Option<&str>,
    passphrase: &str,
) -> Result<bool, String> {
    for id in store.list_ids() {
        if exclude_id == Some(id.as_str()) {
            continue;
        }
        let vault_path = store.vault_path(&id);
        if !vault_path.exists() {
            continue;
        }
        if let Ok((key, _)) = vault::derive_for_vault(&vault_path, passphrase) {
            if matches!(vault::verify_key(&vault_path, &key), Ok(true)) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[tauri::command]
async fn admin_list_slots(
    state: State<'_, Arc<VaultState>>,
) -> Result<AdminSlotsResponse, String> {
    let vault = state.inner().clone();
    let snapshot = vault.admin_snapshot()?;
    let index = vault.store.load(&snapshot.key)?;
    Ok(AdminSlotsResponse {
        active_id: snapshot.id,
        slots: index.slots,
    })
}

#[tauri::command]
async fn admin_create_slot(
    state: State<'_, Arc<VaultState>>,
    label: String,
    passphrase: String,
) -> Result<SlotMeta, String> {
    let vault = state.inner().clone();
    let snapshot = vault.admin_snapshot()?;
    if passphrase.is_empty() {
        return Err("Enter a passphrase.".to_string());
    }
    let label = {
        let trimmed = label.trim();
        if trimmed.is_empty() {
            "Account".to_string()
        } else {
            trimmed.chars().take(64).collect()
        }
    };
    let passphrase = Zeroizing::new(passphrase);
    let vault_task = vault.clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<SlotMeta, String> {
        let mut index = vault_task.store.load(&snapshot.key)?;
        if passphrase_matches_other_slot(&vault_task.store, None, &passphrase)? {
            return Err("That passphrase is already assigned to another account.".to_string());
        }
        let id = vault_task.store.new_id();
        let temp_dir = vault_task.paths.root.join(format!("slot-init-{id}"));
        std::fs::create_dir_all(&temp_dir)
            .map_err(|e| format!("Failed to create temporary profile: {e}"))?;
        let vault_path = vault_task.store.vault_path(&id);
        let result = vault::create_new_vault(&temp_dir, &vault_path, &passphrase);
        let _ = vault::wipe_dir_with_retry(&temp_dir, 10);
        result?;
        let meta = SlotMeta {
            id,
            label,
            is_admin: false,
        };
        index.slots.push(meta.clone());
        if let Err(err) = vault_task.store.save(&snapshot.key, &index) {
            let _ = vault::wipe_file(&vault_path);
            return Err(err);
        }
        Ok(meta)
    })
    .await
    .map_err(|e| format!("Create slot task failed: {e}"))?
}

#[tauri::command]
async fn admin_delete_slot(
    state: State<'_, Arc<VaultState>>,
    id: String,
) -> Result<(), String> {
    let vault = state.inner().clone();
    let snapshot = vault.admin_snapshot()?;
    if id == snapshot.id {
        return Err("Cannot remove the active admin account.".to_string());
    }
    let vault_task = vault.clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        let mut index = vault_task.store.load(&snapshot.key)?;
        let position = index
            .slots
            .iter()
            .position(|slot| slot.id == id)
            .ok_or_else(|| "Account not found.".to_string())?;
        if index.slots[position].is_admin {
            return Err("Cannot remove the admin account.".to_string());
        }
        let vault_path = vault_task.store.vault_path(&id);
        index.slots.remove(position);
        vault_task.store.save(&snapshot.key, &index)?;
        let _ = vault::wipe_file(&vault_path);
        Ok(())
    })
    .await
    .map_err(|e| format!("Delete slot task failed: {e}"))?
}

#[tauri::command]
async fn admin_rename_slot(
    state: State<'_, Arc<VaultState>>,
    id: String,
    label: String,
) -> Result<(), String> {
    let vault = state.inner().clone();
    let snapshot = vault.admin_snapshot()?;
    let label: String = label.trim().chars().take(64).collect();
    if label.is_empty() {
        return Err("Enter a label.".to_string());
    }
    let mut index = vault.store.load(&snapshot.key)?;
    let slot = index
        .slots
        .iter_mut()
        .find(|slot| slot.id == id)
        .ok_or_else(|| "Account not found.".to_string())?;
    slot.label = label;
    vault.store.save(&snapshot.key, &index)
}

#[tauri::command]
async fn admin_change_own_passphrase(
    state: State<'_, Arc<VaultState>>,
    newpass: String,
) -> Result<(), String> {
    let vault = state.inner().clone();
    let snapshot = vault.admin_snapshot()?;
    if newpass.is_empty() {
        return Err("Enter a new passphrase.".to_string());
    }
    let newpass = Zeroizing::new(newpass);
    tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        if passphrase_matches_other_slot(&vault.store, Some(&snapshot.id), &newpass)? {
            return Err("That passphrase is already assigned to another account.".to_string());
        }
        let index = vault.store.load(&snapshot.key)?;
        let vault_path = vault.store.vault_path(&snapshot.id);
        let (new_key, new_header) =
            vault::rekey_vault_with_key(&vault_path, &snapshot.key, &newpass)?;
        vault.store.save(&new_key, &index)?;
        let mut active = vault.active.lock().unwrap();
        if let Some(slot) = active.as_mut() {
            if slot.id == snapshot.id {
                slot.key = new_key;
                slot.header = new_header;
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("Change passphrase task failed: {e}"))?
}

#[tauri::command]
async fn admin_rekey_slot(
    state: State<'_, Arc<VaultState>>,
    id: String,
    old: String,
    newpass: String,
) -> Result<(), String> {
    let vault = state.inner().clone();
    let snapshot = vault.admin_snapshot()?;
    if id == snapshot.id {
        return Err("Use the active account passphrase change.".to_string());
    }
    if newpass.is_empty() {
        return Err("Enter a new passphrase.".to_string());
    }
    let old = Zeroizing::new(old);
    let newpass = Zeroizing::new(newpass);
    let vault_task = vault.clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        let index = vault_task.store.load(&snapshot.key)?;
        if !index.slots.iter().any(|slot| slot.id == id) {
            return Err("Account not found.".to_string());
        }
        if passphrase_matches_other_slot(&vault_task.store, Some(&id), &newpass)? {
            return Err("That passphrase is already assigned to another account.".to_string());
        }
        let vault_path = vault_task.store.vault_path(&id);
        vault::rekey_vault(&vault_path, &old, &newpass)
    })
    .await
    .map_err(|e| format!("Rekey task failed: {e}"))?
}

fn auto_lock_seconds() -> u64 {
    match std::env::var("CINNY_AUTO_LOCK_SECONDS") {
        Ok(value) => value
            .trim()
            .parse::<u64>()
            .unwrap_or(DEFAULT_AUTO_LOCK_SECONDS),
        Err(_) => DEFAULT_AUTO_LOCK_SECONDS,
    }
}

#[cfg(target_os = "windows")]
fn system_idle_millis() -> u64 {
    #[repr(C)]
    struct LastInputInfo {
        cb_size: u32,
        dw_time: u32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetLastInputInfo(plii: *mut LastInputInfo) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetTickCount64() -> u64;
    }

    unsafe {
        let mut info = LastInputInfo {
            cb_size: std::mem::size_of::<LastInputInfo>() as u32,
            dw_time: 0,
        };
        if GetLastInputInfo(&mut info) == 0 {
            return 0;
        }
        let now = GetTickCount64() as u32;
        now.wrapping_sub(info.dw_time) as u64
    }
}

#[cfg(not(target_os = "windows"))]
fn system_idle_millis() -> u64 {
    0
}

fn spawn_idle_watcher(app: AppHandle) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(2));
        let vault = app.state::<Arc<VaultState>>().inner().clone();
        if vault.phase() != PHASE_UNLOCKED {
            continue;
        }
        let limit_seconds = auto_lock_seconds();
        if limit_seconds == 0 {
            continue;
        }
        let idle_ms = system_idle_millis();
        if idle_ms >= limit_seconds.saturating_mul(1000) {
            request_lock(app.clone(), false);
        }
    });
}

pub fn run() {
    for key in ["NO_PROXY", "no_proxy"] {
        let current_val = std::env::var(key).unwrap_or_default();
        if !current_val.contains("localhost") {
            let new_val = if current_val.is_empty() {
                "localhost,127.0.0.1".to_string()
            } else {
                format!("{},localhost,127.0.0.1", current_val)
            };
            std::env::set_var(key, new_val);
        }
    }

    let context = tauri::generate_context!();
    let mut builder = tauri::Builder::default();

    #[cfg(feature = "updater")]
    {
        builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    }

    builder = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_localhost::Builder::new(LOCALHOST_PORT).build())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            vault_status,
            setup_vault,
            unlock_vault,
            lock_app,
            sync_complete,
            set_unread,
            session_info,
            admin_list_slots,
            admin_create_slot,
            admin_delete_slot,
            admin_rename_slot,
            admin_change_own_passphrase,
            admin_rekey_slot
        ])
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let vault = window.app_handle().state::<Arc<VaultState>>().inner().clone();
                if window.label() == MAIN_WINDOW_LABEL {
                    api.prevent_close();
                    if vault.phase() == PHASE_UNLOCKED {
                        close_main_to_tray(window.app_handle().clone());
                    }
                } else if window.label() == LOCK_WINDOW_LABEL {
                    api.prevent_close();
                    if vault.phase() != PHASE_LOCKING {
                        let _ = window.hide();
                    }
                }
            }
        })
        .setup(move |app| {
            #[cfg(feature = "updater")]
            {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let updater = match handle.updater() {
                        Ok(u) => u,
                        Err(e) => {
                            eprintln!("Updater not available: {}", e);
                            return;
                        }
                    };
                    if let Ok(Some(update)) = updater.check().await {
                        let version = update.version.clone();

                        let should_update = handle
                            .dialog()
                            .message(format!(
                                "Version {} is available.\n\nWould you like to update now?",
                                version
                            ))
                            .title("Update Available")
                            .kind(MessageDialogKind::Info)
                            .buttons(MessageDialogButtons::YesNo)
                            .blocking_show();

                        if should_update {
                            if update.download_and_install(|_, _| {}, || {}).await.is_ok() {
                                handle.restart();
                            }
                        }
                    }
                });
            }

            let root = match std::env::var_os("CINNY_DATA_DIR") {
                Some(dir) if !dir.is_empty() => PathBuf::from(dir),
                _ => {
                    let portable_root = std::env::current_exe()
                        .ok()
                        .and_then(|exe| exe.parent().map(|dir| dir.to_path_buf()))
                        .filter(|dir| dir.join("cinny.portable").exists())
                        .map(|dir| dir.join("data"));
                    match portable_root {
                        Some(dir) => dir,
                        None => app
                            .path()
                            .app_local_data_dir()
                            .map_err(|e| format!("Failed to resolve app data directory: {e}"))?,
                    }
                }
            };
            std::fs::create_dir_all(&root)
                .map_err(|e| format!("Failed to create app data directory: {e}"))?;
            let paths = VaultPaths::new(root);

            vault::cleanup_plaintext_dirs(&paths.root);

            let store = SlotsStore::new(&paths.root);
            let initialized = !store.list_ids().is_empty();
            let initial_phase = if initialized {
                PHASE_LOCKED
            } else {
                PHASE_UNINITIALIZED
            };
            let state = Arc::new(VaultState::new(paths, initial_phase));
            app.manage(state.clone());

            setup_tray(app.handle())?;

            app.global_shortcut()
                .on_shortcut("shift+alt+KeyL", move |app, _shortcut, event| {
                    if event.state() == ShortcutState::Pressed {
                        handle_lock_shortcut(app);
                    }
                })
                .map_err(|e| format!("Failed to register Shift+Alt+L shortcut: {e}"))?;
            app.global_shortcut()
                .on_shortcut("shift+alt+KeyC", move |app, _shortcut, event| {
                    if event.state() == ShortcutState::Pressed {
                        handle_lock_close_shortcut(app);
                    }
                })
                .map_err(|e| format!("Failed to register Shift+Alt+C shortcut: {e}"))?;
            app.global_shortcut()
                .on_shortcut("shift+control+KeyQ", move |app, _shortcut, event| {
                    if event.state() == ShortcutState::Pressed {
                        handle_lock_quit_shortcut(app);
                    }
                })
                .map_err(|e| format!("Failed to register Shift+Ctrl+Q shortcut: {e}"))?;

            show_lock_window(app.handle(), &state)?;
            let cleanup_root = state.paths.root.clone();
            let keep_lock_profile = state.lock_profile.lock().unwrap().clone();
            std::thread::spawn(move || {
                vault::cleanup_old_lock_profiles(&cleanup_root, keep_lock_profile.as_deref());
            });
            spawn_idle_watcher(app.handle().clone());

            Ok(())
        });

    let app = builder
        .build(context)
        .expect("error while building tauri application");

    app.run(|app_handle, event| {
        if let RunEvent::ExitRequested { api, .. } = event {
            let vault = app_handle.state::<Arc<VaultState>>().inner().clone();
            if !vault.quitting.load(Ordering::SeqCst) {
                api.prevent_exit();
            }
        }
    });
}
