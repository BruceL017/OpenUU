//! GTK4 Remote Session App Library & `ProxyWindow` multi-window / popup renderer.
//! Supports:
//! - App Library launcher (Full Desktop + running apps + installed apps + search + quit/launch)
//! - Native GTK4 top-level `ProxyWindow` per `MAIN` remote window (and standalone `POPUP` dialogs)
//! - Pixel-accurate `gtk4::Fixed` child `POPUP` / `MENU` overlay composited over parent windows
//!   at scaled `(rel_x, rel_y)` with popup hit-testing (solving Wayland's lack of global window positioning!)
//! - Mouse move/down/up/drag, smooth wheel/trackpad scroll, hardware `evdev -> CGKeyCode` keyboard,
//!   local CJK/Chinese `IMMulticontext` `TextCommitEvent`, file drag-and-drop, and remote window resize.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::client::clipboard::ClipboardSyncManager;
use crate::client::key_router::{
    KeyInputRouter, KeyPressPlan, KeyReleasePlan, KeyWireEvent, LocalModifierState,
};
use crate::client::session::{RemotePeerSession, SessionUiEvent};
use crate::i18n::tr;
use crate::keycode::{build_client_modifiers, MOD_CMD, MOD_CTRL};
use crate::models::{
    KeyboardInputMode, LinuxPrefs, RemoteAppSummary, WindowTopologyItem, FULL_DESKTOP_WINDOW_ID,
    LOCKED_ORIGINAL,
};

struct ChildOverlayEntry {
    item: WindowTopologyItem,
    picture: gtk4::Picture,
}

struct ActiveProxyWindow {
    window_id: u32,
    gtk_win: gtk4::Window,
    main_picture: gtk4::Picture,
    popup_fixed: gtk4::Fixed,
    telemetry_label: gtk4::Label,
    quality_dd: gtk4::DropDown,
    host_screen_btn: gtk4::ToggleButton,
    updating_screen_btn: Rc<Cell<bool>>,
    raw_kb_btn: gtk4::ToggleButton,
    updating_kb_btn: Rc<Cell<bool>>,
    key_router: Rc<RefCell<KeyInputRouter>>,
    im_ctx: gtk4::IMMulticontext,
    logical_size: Rc<Cell<(f32, f32)>>,
    suppress_resize_until_ms: Rc<Cell<i64>>,
    child_overlays: Rc<RefCell<HashMap<u32, ChildOverlayEntry>>>,
}

pub struct SessionWindowController {
    app: gtk4::Application,
    session: Arc<RemotePeerSession>,
    clipboard: ClipboardSyncManager,
    prefs: Rc<RefCell<LinuxPrefs>>,
    library_win: gtk4::Window,
    apps_list_box: gtk4::ListBox,
    search_entry: gtk4::SearchEntry,
    status_banner: gtk4::Label,
    proxy_windows: RefCell<HashMap<u32, ActiveProxyWindow>>,
    cached_apps: RefCell<Vec<RemoteAppSummary>>,
    link_badge_text: RefCell<String>,
}

impl SessionWindowController {
    pub fn present(
        app: &gtk4::Application,
        session: Arc<RemotePeerSession>,
        prefs: Rc<RefCell<LinuxPrefs>>,
    ) -> Rc<Self> {
        let library_win = gtk4::Window::builder()
            .application(app)
            .title(format!("OpenUU — {}", session.target()))
            .default_width(680)
            .default_height(560)
            .build();

        let header = gtk4::HeaderBar::new();
        let refresh_btn = gtk4::Button::with_label(tr("刷新列表", "Refresh"));
        let full_desktop_btn = gtk4::Button::with_label(tr("进入整屏桌面", "Full Desktop"));
        full_desktop_btn.add_css_class("suggested-action");
        let disconnect_btn = gtk4::Button::with_label(tr("断开连接", "Disconnect"));
        disconnect_btn.add_css_class("destructive-action");

        header.pack_start(&refresh_btn);
        header.pack_end(&disconnect_btn);
        header.pack_end(&full_desktop_btn);
        library_win.set_titlebar(Some(&header));

        let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        root_box.set_margin_top(14);
        root_box.set_margin_bottom(14);
        root_box.set_margin_start(16);
        root_box.set_margin_end(16);

        let status_banner = gtk4::Label::new(Some(tr(
            "正在握手并获取远程应用列表...",
            "Handshaking & fetching remote applications...",
        )));
        status_banner.set_xalign(0.0);
        status_banner.add_css_class("dim-label");

        let search_entry = gtk4::SearchEntry::new();
        search_entry.set_placeholder_text(Some(tr(
            "搜索运行中或已安装的远程应用（单击启动单应用独立窗口）...",
            "Search running or installed remote apps (click to stream single app window)...",
        )));

        let scroller = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vexpand(true)
            .build();
        let apps_list_box = gtk4::ListBox::new();
        apps_list_box.set_selection_mode(gtk4::SelectionMode::None);
        apps_list_box.add_css_class("boxed-list");
        scroller.set_child(Some(&apps_list_box));

        root_box.append(&status_banner);
        root_box.append(&search_entry);
        root_box.append(&scroller);
        library_win.set_child(Some(&root_box));

        let ctrl = Rc::new(Self {
            app: app.clone(),
            session: session.clone(),
            clipboard: ClipboardSyncManager::new(),
            prefs,
            library_win: library_win.clone(),
            apps_list_box,
            search_entry: search_entry.clone(),
            status_banner,
            proxy_windows: RefCell::new(HashMap::new()),
            cached_apps: RefCell::new(Vec::new()),
            link_badge_text: RefCell::new("LAN".to_string()),
        });

        {
            let sess = session.clone();
            refresh_btn.connect_clicked(move |_| {
                sess.refresh_apps(true);
            });
        }
        {
            let c = ctrl.clone();
            full_desktop_btn.connect_clicked(move |_| {
                c.session.start_full_desktop();
                c.ensure_proxy_window(
                    FULL_DESKTOP_WINDOW_ID,
                    tr("远程整屏桌面", "Remote Full Desktop"),
                    1280.0,
                    800.0,
                );
            });
        }
        {
            let c = ctrl.clone();
            disconnect_btn.connect_clicked(move |_| {
                c.close_all();
            });
        }
        {
            let c = ctrl.clone();
            search_entry.connect_search_changed(move |_| {
                c.rebuild_apps_list();
            });
        }
        {
            let c = ctrl.clone();
            library_win.connect_close_request(move |_| {
                c.close_all();
                glib::Propagation::Proceed
            });
        }

        // Periodic local->remote clipboard sync timer while session is connected
        {
            let c = ctrl.clone();
            glib::timeout_add_local(Duration::from_millis(900), move || {
                if !c.session.is_connected() {
                    return glib::ControlFlow::Continue;
                }
                if c.prefs.borrow().clipboard_sync {
                    c.clipboard.poll_and_push_local(c.session.bridge().clone());
                }
                c.refresh_telemetry_labels();
                glib::ControlFlow::Continue
            });
        }

        // Pump session UI events on GTK main thread
        {
            let c = ctrl.clone();
            let rx = session.ui_events();
            glib::MainContext::default().spawn_local(async move {
                while let Ok(evt) = rx.recv().await {
                    c.handle_ui_event(evt);
                }
            });
        }

        library_win.present();
        ctrl
    }

    fn handle_ui_event(self: &Rc<Self>, evt: SessionUiEvent) {
        match evt {
            SessionUiEvent::StatusChanged(msg) => {
                self.status_banner.set_text(&msg);
            }
            SessionUiEvent::AppsUpdated(apps) => {
                let running_cnt = apps.iter().filter(|a| !a.is_installed_only).count();
                self.status_banner.set_text(&format!(
                    "{}: {} ({}: {})",
                    tr("已连接至", "Connected to"),
                    self.session.target(),
                    tr("运行中应用", "Running apps"),
                    running_cnt
                ));
                *self.cached_apps.borrow_mut() = apps;
                self.rebuild_apps_list();
            }
            SessionUiEvent::TopologyUpdated(items) => {
                self.reconcile_topology(&items);
            }
            SessionUiEvent::VideoWindowDiscovered(wid) => {
                if !self.proxy_windows.borrow().contains_key(&wid) {
                    // Check if it belongs to a child popup overlay first
                    let is_child = self
                        .session
                        .topology()
                        .iter()
                        .any(|t| t.window_id == wid && t.kind != 0 && t.parent_window_id != 0);
                    if !is_child {
                        let title = if wid == FULL_DESKTOP_WINDOW_ID {
                            tr("远程整屏桌面", "Remote Full Desktop").to_string()
                        } else {
                            format!("Remote Window #{wid}")
                        };
                        self.ensure_proxy_window(wid, &title, 1024.0, 680.0);
                    }
                }
            }
            SessionUiEvent::LinkQuality {
                link_mode,
                rtt_ms,
                physical_lan,
                ..
            } => {
                let tag = if physical_lan {
                    "LAN"
                } else {
                    &link_mode.to_uppercase()
                };
                *self.link_badge_text.borrow_mut() = format!("{tag} · {rtt_ms}ms");
                self.refresh_telemetry_labels();
            }
            SessionUiEvent::HostScreenPowerUpdated {
                supported,
                allowed_by_host,
                physical_lan,
                screen_off_active,
                ..
            } => {
                for pw in self.proxy_windows.borrow().values() {
                    pw.host_screen_btn.set_visible(supported);
                    pw.host_screen_btn
                        .set_sensitive(supported && allowed_by_host && physical_lan);
                    pw.updating_screen_btn.set(true);
                    pw.host_screen_btn.set_active(screen_off_active);
                    pw.updating_screen_btn.set(false);
                    let tip = if !physical_lan {
                        tr(
                            "熄屏被控仅限物理局域网直连可用 (#36 安全策略)",
                            "Host screen-off is restricted to direct physical LAN (#36 security policy)",
                        )
                    } else if !allowed_by_host {
                        tr("需要在被控端开启「允许局域网熄屏被控」", "Enable LAN screen-off permission on Host")
                    } else {
                        tr("切换被控设备物理屏幕熄屏/亮屏 (仅限局域网)", "Toggle Host physical screen off/on (LAN only)")
                    };
                    pw.host_screen_btn.set_tooltip_text(Some(tip));
                }
            }
            SessionUiEvent::CursorUpdated { kind } => {
                let css_cursor = match kind.as_str() {
                    "ibeam" => "text",
                    "pointing_hand" => "pointer",
                    "resize_lr" => "ew-resize",
                    "resize_ud" => "ns-resize",
                    "open_hand" => "grab",
                    "closed_hand" => "grabbing",
                    "crosshair" => "crosshair",
                    _ => "default",
                };
                for pw in self.proxy_windows.borrow().values() {
                    pw.main_picture.set_cursor_from_name(Some(css_cursor));
                }
            }
            SessionUiEvent::ClipboardReceived {
                content_hash,
                clip_kind,
                text,
                image_b64,
            } => {
                if self.prefs.borrow().clipboard_sync {
                    self.clipboard
                        .apply_remote_clipboard(&content_hash, clip_kind, &text, &image_b64);
                }
            }
            SessionUiEvent::FileTransferProgress {
                filename,
                received_bytes,
                total_bytes,
                state,
                ..
            } => {
                let pct = if total_bytes > 0 {
                    (received_bytes * 100) / total_bytes
                } else {
                    100
                };
                let msg = match state {
                    0 => format!("{} {filename} (100%)", tr("文件传输完成：", "File sent:")),
                    3 => format!("{} {filename}", tr("文件传输失败：", "File transfer failed:")),
                    _ => format!("{} {filename} ({pct}%)", tr("正在发送文件：", "Sending file:")),
                };
                self.status_banner.set_text(&msg);
            }
            SessionUiEvent::Disconnected(reason) => {
                self.status_banner
                    .set_text(&format!("{}: {reason}", tr("连接已断开", "Disconnected")));
                self.shutdown_proxy_windows(false);
            }
        }
    }

    fn rebuild_apps_list(self: &Rc<Self>) {
        while let Some(child) = self.apps_list_box.first_child() {
            self.apps_list_box.remove(&child);
        }

        let query = self.search_entry.text().to_ascii_lowercase();
        let apps = self.cached_apps.borrow().clone();

        for app_info in apps {
            if !query.is_empty() {
                let hay = format!(
                    "{} {} {}",
                    app_info.name.to_ascii_lowercase(),
                    app_info.english_name.to_ascii_lowercase(),
                    app_info.bundle_id.to_ascii_lowercase()
                );
                if !hay.contains(&query) {
                    continue;
                }
            }

            let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
            row.set_margin_top(8);
            row.set_margin_bottom(8);
            row.set_margin_start(12);
            row.set_margin_end(12);

            let icon_img = if !app_info.icon_png_b64.is_empty() {
                if let Ok(png) = BASE64_STD.decode(&app_info.icon_png_b64) {
                    let gbytes = glib::Bytes::from_owned(png);
                    if let Ok(tex) = gdk::Texture::from_bytes(&gbytes) {
                        let img = gtk4::Image::from_paintable(Some(&tex));
                        img.set_pixel_size(36);
                        img
                    } else {
                        let img = gtk4::Image::from_icon_name("application-x-executable");
                        img.set_pixel_size(36);
                        img
                    }
                } else {
                    let img = gtk4::Image::from_icon_name("application-x-executable");
                    img.set_pixel_size(36);
                    img
                }
            } else {
                let img = gtk4::Image::from_icon_name("application-x-executable");
                img.set_pixel_size(36);
                img
            };

            let title_box = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
            title_box.set_hexpand(true);
            let name_lbl = gtk4::Label::new(Some(&app_info.name));
            name_lbl.set_xalign(0.0);
            name_lbl.add_css_class("heading");

            let sub_text = if app_info.is_installed_only {
                tr("已安装 · 点击远程启动", "Installed · Click to launch").to_string()
            } else if let Some(first_win) = app_info.windows.first() {
                if !first_win.title.is_empty() {
                    format!("{} ({} {})", first_win.title, app_info.window_count, tr("个窗口", "windows"))
                } else {
                    format!("{} {}", app_info.window_count, tr("个活动窗口", "active windows"))
                }
            } else {
                app_info.bundle_id.clone()
            };
            let sub_lbl = gtk4::Label::new(Some(&sub_text));
            sub_lbl.set_xalign(0.0);
            sub_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            sub_lbl.add_css_class("dim-label");

            title_box.append(&name_lbl);
            title_box.append(&sub_lbl);

            let open_btn = gtk4::Button::with_label(if app_info.is_installed_only {
                tr("启动并远控", "Launch")
            } else {
                tr("单窗远控", "Open Window")
            });
            open_btn.add_css_class("suggested-action");

            let bundle_id = app_info.bundle_id.clone();
            let primary_wid = app_info
                .windows
                .first()
                .map(|w| w.window_id)
                .unwrap_or(0);
            let is_installed = app_info.is_installed_only;
            let c = self.clone();

            open_btn.connect_clicked(move |_| {
                if is_installed {
                    let _ = c.session.bridge().send_app_action(0, &bundle_id, 0, 0);
                }
                c.session.start_app_window(&bundle_id, primary_wid);
            });

            row.append(&icon_img);
            row.append(&title_box);
            row.append(&open_btn);

            if !app_info.is_installed_only && !app_info.cannot_quit && app_info.pid > 0 {
                let quit_btn = gtk4::Button::with_label(tr("退出", "Quit"));
                let bid = app_info.bundle_id.clone();
                let pid = app_info.pid;
                let br = self.session.bridge().clone();
                quit_btn.connect_clicked(move |_| {
                    let _ = br.send_app_action(3, &bid, pid, primary_wid);
                });
                row.append(&quit_btn);
            }

            self.apps_list_box.append(&row);
        }
    }

    fn reconcile_topology(self: &Rc<Self>, items: &[WindowTopologyItem]) {
        let mut active_main_ids = Vec::new();
        let mut children_by_parent: HashMap<u32, Vec<WindowTopologyItem>> = HashMap::new();

        for item in items {
            if item.kind == 0 || item.parent_window_id == 0 {
                active_main_ids.push(item.window_id);
                self.ensure_proxy_window(
                    item.window_id,
                    if item.title.is_empty() {
                        "OpenUU Remote Window"
                    } else {
                        &item.title
                    },
                    item.width.max(320.0),
                    item.height.max(240.0),
                );
                if let Some(pw) = self.proxy_windows.borrow().get(&item.window_id) {
                    if !item.title.is_empty() {
                        pw.gtk_win.set_title(Some(&format!("{} — OpenUU", item.title)));
                    }
                    if item.width >= 64.0 && item.height >= 48.0 {
                        let prev = pw.logical_size.get();
                        if (prev.0 - item.width).abs() > 2.0 || (prev.1 - item.height).abs() > 2.0 {
                            pw.suppress_resize_until_ms
                                .set(glib::monotonic_time() / 1000 + 600);
                            pw.logical_size.set((item.width, item.height));
                        }
                    }
                }
            } else {
                children_by_parent
                    .entry(item.parent_window_id)
                    .or_default()
                    .push(item.clone());
            }
        }

        // Reconcile child popup/menu overlays inside each parent ProxyWindow
        for (&parent_id, pw) in self.proxy_windows.borrow().iter() {
            let desired = children_by_parent.remove(&parent_id).unwrap_or_default();
            let mut overlays = pw.child_overlays.borrow_mut();

            // Remove closed popups
            let stale_ids: Vec<u32> = overlays
                .keys()
                .copied()
                .filter(|cid| !desired.iter().any(|d| d.window_id == *cid))
                .collect();
            for cid in stale_ids {
                if let Some(removed) = overlays.remove(&cid) {
                    pw.popup_fixed.remove(&removed.picture);
                }
            }

            let (parent_log_w, parent_log_h) = pw.logical_size.get();
            let canvas_w = (pw.main_picture.width() as f32).max(parent_log_w).max(1.0);
            let canvas_h = (pw.main_picture.height() as f32).max(parent_log_h).max(1.0);
            let sx = canvas_w / parent_log_w.max(1.0);
            let sy = canvas_h / parent_log_h.max(1.0);

            for child in desired {
                let px = (child.rel_x * sx).max(0.0) as f64;
                let py = (child.rel_y * sy).max(0.0) as f64;
                let pw_w = (child.width * sx).round().max(16.0) as i32;
                let pw_h = (child.height * sy).round().max(16.0) as i32;

                if let Some(existing) = overlays.get_mut(&child.window_id) {
                    existing.item = child;
                    existing.picture.set_size_request(pw_w, pw_h);
                    pw.popup_fixed.move_(&existing.picture, px, py);
                } else {
                    let pic = gtk4::Picture::new();
                    pic.set_content_fit(gtk4::ContentFit::Fill);
                    pic.set_can_shrink(true);
                    pic.set_size_request(pw_w, pw_h);
                    pw.popup_fixed.put(&pic, px, py);

                    // Attach child decoder frame stream
                    let dec = self.session.decoder_for(child.window_id);
                    let rx = dec.frame_receiver();
                    let pic_weak = pic.downgrade();
                    glib::MainContext::default().spawn_local(async move {
                        while let Ok(frame) = rx.recv().await {
                            let Some(pic_live) = pic_weak.upgrade() else {
                                break;
                            };
                            let gbytes = glib::Bytes::from_owned(frame.rgba);
                            let tex = gdk::MemoryTexture::new(
                                frame.width as i32,
                                frame.height as i32,
                                gdk::MemoryFormat::R8g8b8a8,
                                &gbytes,
                                frame.stride,
                            );
                            pic_live.set_paintable(Some(&tex));
                        }
                    });

                    overlays.insert(
                        child.window_id,
                        ChildOverlayEntry {
                            item: child,
                            picture: pic,
                        },
                    );
                }
            }
        }
    }

    fn ensure_proxy_window(self: &Rc<Self>, window_id: u32, title: &str, init_w: f32, init_h: f32) {
        if let Some(existing) = self.proxy_windows.borrow().get(&window_id) {
            existing.gtk_win.present();
            return;
        }

        let gtk_win = gtk4::Window::builder()
            .application(&self.app)
            .title(format!("{title} — OpenUU"))
            .default_width(init_w.round().clamp(360.0, 1920.0) as i32)
            .default_height(init_h.round().clamp(260.0, 1200.0) as i32)
            .build();

        let header = gtk4::HeaderBar::new();
        let telemetry_label = gtk4::Label::new(Some("H.264 · -- fps"));
        telemetry_label.add_css_class("caption");
        telemetry_label.add_css_class("dim-label");

        // Display order is independent of the wire IDs saved in preferences.
        let quality_choices = [
            (0, tr("画质: 自动", "Quality: Auto")),
            (1, tr("画质: 原画", "Quality: High")),
            (LOCKED_ORIGINAL, tr("画质: 锁原画", "Quality: Locked Original")),
            (2, tr("画质: 均衡", "Quality: Balanced")),
            (3, tr("画质: 流畅", "Quality: Smooth")),
            (4, tr("画质: 省流", "Quality: Saver")),
        ];
        let quality_dd = gtk4::DropDown::from_strings(&quality_choices.map(|(_, label)| label));
        quality_dd.set_focus_on_click(false);
        quality_dd.set_tooltip_text(Some(tr(
            "锁原画保持分辨率（长边最高 2560 像素），带宽不足时降低帧率。",
            "Locked Original keeps resolution fixed up to 2560 px and reduces FPS on slow links.",
        )));
        let current = self.session.quality_mode();
        let selected = quality_choices.iter().position(|&(mode, _)| mode == current);
        quality_dd.set_selected(selected.unwrap_or(0) as u32);
        {
            let weak = Rc::downgrade(self);
            quality_dd.connect_selected_notify(move |dd| {
                let Some(ctrl) = weak.upgrade() else { return };
                let index = dd.selected();
                let Some(&(mode, _)) = quality_choices.get(index as usize) else { return };
                if ctrl.session.quality_mode() == mode {
                    return;
                }
                ctrl.session.set_quality_mode(mode);
                ctrl.prefs.borrow_mut().quality_mode = mode;
                ctrl.prefs.borrow().save();
                for window in ctrl.proxy_windows.borrow().values() {
                    if window.quality_dd.selected() != index {
                        window.quality_dd.set_selected(index);
                    }
                }
            });
        }

        let init_kb_mode = self.prefs.borrow().effective_keyboard_mode();
        let raw_kb_btn = gtk4::ToggleButton::with_label(tr("直通键盘", "Raw Keys"));
        raw_kb_btn.set_focus_on_click(false);
        raw_kb_btn.set_active(init_kb_mode == KeyboardInputMode::RawHardware);
        raw_kb_btn.set_tooltip_text(Some(tr(
            "默认关闭（智能本地输入法，支持中英文打字与死键）；开启后绕过本地输入法直通物理扫描码（适配远端输入法或游戏长按 WASD）",
            "Off: Smart Local IME (ASCII, CJK & dead keys). On: Raw physical keycodes (remote OS IME or gaming key-hold)",
        )));
        let updating_kb_btn = Rc::new(Cell::new(false));

        let audio_btn = gtk4::ToggleButton::with_label(tr("远程声音", "Audio"));
        audio_btn.set_focus_on_click(false);
        audio_btn.set_active(self.session.audio_preferences().0);
        let mute_host_btn = gtk4::ToggleButton::with_label(tr("受控静音", "Mute Host"));
        mute_host_btn.set_focus_on_click(false);
        mute_host_btn.set_active(self.session.audio_preferences().1);

        let host_screen_btn = gtk4::ToggleButton::with_label(tr("受控熄屏", "Screen Off"));
        host_screen_btn.set_focus_on_click(false);
        host_screen_btn.set_visible(false);
        let updating_screen_btn = Rc::new(Cell::new(false));
        {
            let br = self.session.bridge().clone();
            let guard_flag = updating_screen_btn.clone();
            host_screen_btn.connect_toggled(move |btn| {
                if !guard_flag.get() {
                    let _ = br.send_host_screen_power_req(btn.is_active());
                }
            });
        }
        {
            let sess = self.session.clone();
            let mh = mute_host_btn.clone();
            audio_btn.connect_toggled(move |ab| {
                sess.set_audio_preferences(ab.is_active(), mh.is_active());
            });
        }
        {
            let sess = self.session.clone();
            let ab = audio_btn.clone();
            mute_host_btn.connect_toggled(move |mh| {
                sess.set_audio_preferences(ab.is_active(), mh.is_active());
            });
        }

        let kf_btn = gtk4::Button::with_label(tr("刷新画面", "Refresh"));
        kf_btn.set_focus_on_click(false);
        {
            let br = self.session.bridge().clone();
            kf_btn.connect_clicked(move |_| {
                let _ = br.request_keyframe(window_id);
            });
        }

        let fs_btn = gtk4::Button::with_label(tr("全屏", "Fullscreen"));
        fs_btn.set_focus_on_click(false);
        {
            let win_weak = gtk_win.downgrade();
            fs_btn.connect_clicked(move |_| {
                if let Some(w) = win_weak.upgrade() {
                    if w.is_fullscreen() {
                        w.unfullscreen();
                    } else {
                        w.fullscreen();
                    }
                }
            });
        }

        header.pack_start(&telemetry_label);
        header.pack_end(&fs_btn);
        header.pack_end(&kf_btn);
        header.pack_end(&host_screen_btn);
        header.pack_end(&mute_host_btn);
        header.pack_end(&audio_btn);
        header.pack_end(&raw_kb_btn);
        header.pack_end(&quality_dd);
        gtk_win.set_titlebar(Some(&header));

        let overlay = gtk4::Overlay::new();
        overlay.set_hexpand(true);
        overlay.set_vexpand(true);
        overlay.set_focusable(true);

        let main_picture = gtk4::Picture::new();
        main_picture.set_content_fit(gtk4::ContentFit::Fill);
        main_picture.set_can_shrink(true);
        main_picture.set_hexpand(true);
        main_picture.set_vexpand(true);
        overlay.set_child(Some(&main_picture));

        let popup_fixed = gtk4::Fixed::new();
        popup_fixed.set_can_target(false);
        overlay.add_overlay(&popup_fixed);

        gtk_win.set_child(Some(&overlay));

        let logical_size = Rc::new(Cell::new((init_w.max(1.0), init_h.max(1.0))));
        let suppress_resize_until_ms = Rc::new(Cell::new(glib::monotonic_time() / 1000 + 800));
        let child_overlays: Rc<RefCell<HashMap<u32, ChildOverlayEntry>>> =
            Rc::new(RefCell::new(HashMap::new()));
        let key_router = Rc::new(RefCell::new(KeyInputRouter::new(init_kb_mode)));
        let im_ctx = gtk4::IMMulticontext::new();
        im_ctx.set_client_widget(Some(&overlay));

        {
            let c = self.clone();
            let guard_flag = updating_kb_btn.clone();
            let ov_weak = overlay.downgrade();
            raw_kb_btn.connect_toggled(move |btn| {
                if !guard_flag.get() {
                    let mode = if btn.is_active() {
                        KeyboardInputMode::RawHardware
                    } else {
                        KeyboardInputMode::SmartIme
                    };
                    c.apply_keyboard_mode(mode);
                    if let Some(ov) = ov_weak.upgrade() {
                        ov.grab_focus();
                    }
                }
            });
        }

        self.attach_input_controllers(
            window_id,
            &overlay,
            &main_picture,
            &im_ctx,
            key_router.clone(),
            logical_size.clone(),
            child_overlays.clone(),
        );

        // Subscribe to decoded RGBA frames for this window
        {
            let dec = self.session.decoder_for(window_id);
            let rx = dec.frame_receiver();
            let pic_weak = main_picture.downgrade();
            let log_cell = logical_size.clone();
            glib::MainContext::default().spawn_local(async move {
                while let Ok(frame) = rx.recv().await {
                    let Some(pic) = pic_weak.upgrade() else {
                        break;
                    };
                    if frame.logical_width > 0 && frame.logical_height > 0 {
                        log_cell.set((frame.logical_width as f32, frame.logical_height as f32));
                    }
                    let gbytes = glib::Bytes::from_owned(frame.rgba);
                    let tex = gdk::MemoryTexture::new(
                        frame.width as i32,
                        frame.height as i32,
                        gdk::MemoryFormat::R8g8b8a8,
                        &gbytes,
                        frame.stride,
                    );
                    pic.set_paintable(Some(&tex));
                }
            });
        }

        // Send debounced ResizeWindowRequest when user manually resizes single-app ProxyWindow
        if window_id != FULL_DESKTOP_WINDOW_ID {
            let pending_resize: Rc<Cell<Option<(i32, i32)>>> = Rc::new(Cell::new(None));
            let timer_active = Rc::new(Cell::new(false));
            let br = self.session.bridge().clone();
            let sup_cell = suppress_resize_until_ms.clone();
            let log_cell = logical_size.clone();

            let schedule_resize = move |w: i32, h: i32| {
                let now_ms = glib::monotonic_time() / 1000;
                if now_ms < sup_cell.get() || w < 120 || h < 80 {
                    return;
                }
                let (cur_lw, cur_lh) = log_cell.get();
                if (w as f32 - cur_lw).abs() < 4.0 && (h as f32 - cur_lh).abs() < 4.0 {
                    return;
                }
                pending_resize.set(Some((w, h)));
                if !timer_active.get() {
                    timer_active.set(true);
                    let pr = pending_resize.clone();
                    let ta = timer_active.clone();
                    let br_inner = br.clone();
                    glib::timeout_add_local(Duration::from_millis(180), move || {
                        ta.set(false);
                        if let Some((rw, rh)) = pr.take() {
                            let _ = br_inner.send_resize_window(window_id, rw as f32, rh as f32);
                        }
                        glib::ControlFlow::Break
                    });
                }
            };

            let sr1 = schedule_resize.clone();
            gtk_win.connect_default_width_notify(move |w| {
                sr1(w.width(), w.height());
            });
            gtk_win.connect_default_height_notify(move |w| {
                schedule_resize(w.width(), w.height());
            });
        }

        {
            let c = self.clone();
            gtk_win.connect_close_request(move |_| {
                if let Some(removed) = c.proxy_windows.borrow_mut().remove(&window_id) {
                    let released = removed.key_router.borrow_mut().on_focus_lost();
                    let br = c.session.bridge();
                    for evt in released {
                        dispatch_key_wire_event(br, evt);
                    }
                    removed.im_ctx.reset();
                    removed.im_ctx.focus_out();
                    removed.im_ctx.set_client_widget(None::<&gtk4::Widget>);
                }
                c.session.stop_window(window_id);
                glib::Propagation::Proceed
            });
        }

        self.proxy_windows.borrow_mut().insert(
            window_id,
            ActiveProxyWindow {
                window_id,
                gtk_win: gtk_win.clone(),
                main_picture,
                popup_fixed,
                telemetry_label,
                quality_dd,
                host_screen_btn,
                updating_screen_btn,
                raw_kb_btn,
                updating_kb_btn,
                key_router,
                im_ctx,
                logical_size,
                suppress_resize_until_ms,
                child_overlays,
            },
        );

        gtk_win.present();
        overlay.grab_focus();
    }

    fn apply_keyboard_mode(&self, mode: KeyboardInputMode) {
        self.prefs.borrow_mut().keyboard_mode = mode;
        self.prefs.borrow().save();

        let br = self.session.bridge();
        let is_raw = mode == KeyboardInputMode::RawHardware;
        for pw in self.proxy_windows.borrow().values() {
            let released = pw.key_router.borrow_mut().set_mode(mode);
            for evt in released {
                dispatch_key_wire_event(br, evt);
            }
            pw.im_ctx.reset();
            if is_raw {
                pw.im_ctx.focus_out();
            } else if pw.gtk_win.is_active() {
                pw.im_ctx.focus_in();
            }
            pw.updating_kb_btn.set(true);
            pw.raw_kb_btn.set_active(is_raw);
            pw.updating_kb_btn.set(false);
        }
    }

    fn attach_input_controllers(
        self: &Rc<Self>,
        main_window_id: u32,
        overlay: &gtk4::Overlay,
        picture: &gtk4::Picture,
        im_ctx: &gtk4::IMMulticontext,
        key_router: Rc<RefCell<KeyInputRouter>>,
        logical_size: Rc<Cell<(f32, f32)>>,
        child_overlays: Rc<RefCell<HashMap<u32, ChildOverlayEntry>>>,
    ) {
        let active_button_down = Rc::new(Cell::new(None::<u32>));
        let active_target_wid = Rc::new(Cell::new(main_window_id));

        let resolve_kbd_wid = {
            let target_cell = active_target_wid.clone();
            let children = child_overlays.clone();
            move || -> u32 {
                let candidate = target_cell.get();
                if candidate != main_window_id {
                    if let Some(entry) = children.borrow().get(&candidate) {
                        if entry.item.kind != 2 {
                            return candidate;
                        }
                    }
                    target_cell.set(main_window_id);
                }
                main_window_id
            }
        };

        // Helper mapping widget (wx, wy) -> target `(window_id, remote_x, remote_y)`, hit-testing popups first!
        let map_point = {
            let pic_weak = picture.downgrade();
            let log_cell = logical_size.clone();
            let children = child_overlays.clone();
            move |wx: f64, wy: f64| -> (u32, f32, f32) {
                let (lw, lh) = log_cell.get();
                let (cw, ch) = pic_weak
                    .upgrade()
                    .map(|p| ((p.width() as f32).max(1.0), (p.height() as f32).max(1.0)))
                    .unwrap_or((lw.max(1.0), lh.max(1.0)));

                let rx = ((wx as f32 / cw) * lw).clamp(0.0, lw.max(1.0));
                let ry = ((wy as f32 / ch) * lh).clamp(0.0, lh.max(1.0));

                // Hit-test topmost child popup/menu overlay
                let mut hit: Option<(u32, u32, f32, f32)> = None;
                for entry in children.borrow().values() {
                    let it = &entry.item;
                    if rx >= it.rel_x
                        && rx <= it.rel_x + it.width
                        && ry >= it.rel_y
                        && ry <= it.rel_y + it.height
                    {
                        let z = it.z_order;
                        if hit.map_or(true, |(best_z, _, _, _)| z >= best_z) {
                            hit = Some((z, it.window_id, rx - it.rel_x, ry - it.rel_y));
                        }
                    }
                }
                if let Some((_, cid, cx, cy)) = hit {
                    (cid, cx, cy)
                } else {
                    (main_window_id, rx, ry)
                }
            }
        };

        // 1. Mouse Move / Drag
        let motion = gtk4::EventControllerMotion::new();
        {
            let br = self.session.bridge().clone();
            let mp = map_point.clone();
            let btn_state = active_button_down.clone();
            motion.connect_motion(move |ctrl, x, y| {
                let (wid, rx, ry) = mp(x, y);
                let mods = gdk_mods_to_wire(ctrl.current_event_state(), false);
                if let Some(btn) = btn_state.get() {
                    let _ = br.send_mouse_event(wid, rx, ry, 3, btn, 0, mods);
                } else {
                    let _ = br.send_mouse_event(wid, rx, ry, 0, 0, 0, mods);
                }
            });
        }
        overlay.add_controller(motion);

        // 2. Mouse Clicks (Left=1->0, Middle=2->2, Right=3->1)
        let click = gtk4::GestureClick::new();
        click.set_button(0);
        {
            let br = self.session.bridge().clone();
            let mp = map_point.clone();
            let btn_state = active_button_down.clone();
            let ov_weak = overlay.downgrade();
            let target_cell = active_target_wid;
            let children = child_overlays;
            let im = im_ctx.clone();
            click.connect_pressed(move |gest, n_press, x, y| {
                if let Some(ov) = ov_weak.upgrade() {
                    ov.grab_focus();
                }
                let wire_btn = match gest.current_button() {
                    3 => 1,
                    2 => 2,
                    _ => 0,
                };
                btn_state.set(Some(wire_btn));
                let (wid, rx, ry) = mp(x, y);
                if wid == main_window_id {
                    target_cell.set(main_window_id);
                } else if let Some(entry) = children.borrow().get(&wid) {
                    if entry.item.kind != 2 {
                        target_cell.set(wid);
                    }
                }
                // Position Fcitx5 / IBus / Wayland text-input candidate popup right below the clicked point
                im.set_cursor_location(&gdk::Rectangle::new(
                    x.round().max(0.0) as i32,
                    y.round().max(0.0) as i32,
                    1,
                    18,
                ));
                let mods = gdk_mods_to_wire(gest.current_event_state(), false);
                let _ = br.send_mouse_event(wid, rx, ry, 1, wire_btn, n_press as u32, mods);
            });
        }
        {
            let br = self.session.bridge().clone();
            let mp = map_point.clone();
            let btn_state = active_button_down;
            click.connect_released(move |gest, n_press, x, y| {
                let wire_btn = match gest.current_button() {
                    3 => 1,
                    2 => 2,
                    _ => 0,
                };
                btn_state.set(None);
                let (wid, rx, ry) = mp(x, y);
                let mods = gdk_mods_to_wire(gest.current_event_state(), false);
                let _ = br.send_mouse_event(wid, rx, ry, 2, wire_btn, n_press as u32, mods);
            });
        }
        overlay.add_controller(click);

        // 3. Smooth & Wheel Scroll
        let pointer_xy = Rc::new(Cell::new((0.0f64, 0.0f64)));
        {
            let pxy = pointer_xy.clone();
            let track = gtk4::EventControllerMotion::new();
            track.connect_motion(move |_, x, y| pxy.set((x, y)));
            overlay.add_controller(track);
        }
        let scroll = gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::BOTH_AXES);
        {
            let br = self.session.bridge().clone();
            let mp = map_point.clone();
            let pxy = pointer_xy;
            scroll.connect_scroll(move |ctrl, dx, dy| {
                let (wx, wy) = pxy.get();
                let (wid, rx, ry) = mp(wx, wy);
                let mods = gdk_mods_to_wire(ctrl.current_event_state(), false);
                // Invert GDK scroll delta signs to match OpenUU wire convention (-dy*36 pixels per wheel step)
                let _ = br.send_scroll_event(
                    wid,
                    rx,
                    ry,
                    (-dx * 36.0) as f32,
                    (-dy * 36.0) as f32,
                    false,
                    mods,
                );
                glib::Propagation::Stop
            });
        }
        overlay.add_controller(scroll);

        // 4. Explicit Keyboard + Local IME (`KeyInputRouter` + `IMMulticontext`)
        // NOTE: Do NOT call `key_ctrl.set_im_context(Some(im_ctx))`! GTK4's built-in IM binding runs
        // `filter_keypress` unconditionally before `key-pressed`, consuming single-character ASCII
        // presses (#49) and hijacking shortcuts like `Ctrl+Shift+U`. Instead, `KeyInputRouter`
        // orchestrates shortcuts/control keys vs `im_ctx.filter_keypress` explicitly without holding
        // any `RefCell` borrow across synchronous GTK IM signals.
        {
            let router = key_router.clone();
            im_ctx.connect_preedit_start(move |_| {
                router.borrow_mut().set_preediting(true);
            });
        }
        {
            let router = key_router.clone();
            im_ctx.connect_preedit_changed(move |ctx| {
                let (preedit, _, _) = ctx.preedit_string();
                router.borrow_mut().set_preediting(!preedit.is_empty());
            });
        }
        {
            let router = key_router.clone();
            im_ctx.connect_preedit_end(move |_| {
                router.borrow_mut().set_preediting(false);
            });
        }
        {
            let br = self.session.bridge().clone();
            let router = key_router.clone();
            let get_wid = resolve_kbd_wid.clone();
            im_ctx.connect_commit(move |_, text| {
                let clean_opt = router.borrow().sanitize_ime_commit(text);
                if let Some(clean) = clean_opt {
                    let _ = br.send_text_commit(get_wid(), &clean);
                }
            });
        }

        let key_ctrl = gtk4::EventControllerKey::new();
        {
            let br = self.session.bridge().clone();
            let sess = self.session.clone();
            let prefs = self.prefs.clone();
            let clip = self.clipboard.clone();
            let router = key_router.clone();
            let im = im_ctx.clone();
            let get_wid = resolve_kbd_wid;
            key_ctrl.connect_key_pressed(move |ctrl, _keyval, keycode, state| {
                let map_mac = prefs.borrow().map_ctrl_to_mac_cmd
                    && sess.peer_os().eq_ignore_ascii_case("macos");
                let target_wid = get_wid();
                let plan = router.borrow_mut().begin_key_press(
                    target_wid,
                    keycode,
                    gdk_to_local_mods(state),
                    map_mac,
                );

                match plan {
                    KeyPressPlan::Ignore => {}
                    KeyPressPlan::SendPhysical(evts) => {
                        for evt in evts {
                            // Flush any brand-new local clipboard text/image right before forwarding Paste (Cmd+V / Ctrl+V)
                            if evt.is_down
                                && !evt.is_repeat
                                && evt.cg_keycode == 9
                                && (evt.modifiers & (MOD_CMD | MOD_CTRL)) != 0
                                && prefs.borrow().clipboard_sync
                            {
                                clip.poll_and_push_local(br.clone());
                            }
                            dispatch_key_wire_event(&br, evt);
                        }
                    }
                    KeyPressPlan::FilterViaIme { fallback_candidate } => {
                        let consumed = ctrl
                            .current_event()
                            .is_some_and(|ev| im.filter_keypress(&ev));
                        if !consumed {
                            if let Some(cand) = fallback_candidate {
                                let evts = router
                                    .borrow_mut()
                                    .complete_unconsumed_ime_press(keycode, cand);
                                for evt in evts {
                                    dispatch_key_wire_event(&br, evt);
                                }
                            }
                        }
                    }
                }
                glib::Propagation::Stop
            });
        }
        {
            let br = self.session.bridge().clone();
            let router = key_router.clone();
            let im = im_ctx.clone();
            key_ctrl.connect_key_released(move |ctrl, _keyval, keycode, _state| {
                let plan = router.borrow_mut().begin_key_release(keycode);
                match plan {
                    KeyReleasePlan::Ignore => {}
                    KeyReleasePlan::SendPhysical(evt) => {
                        dispatch_key_wire_event(&br, evt);
                    }
                    KeyReleasePlan::FilterViaIme => {
                        if let Some(ev) = ctrl.current_event() {
                            let _ = im.filter_keypress(&ev);
                        }
                    }
                }
            });
        }
        overlay.add_controller(key_ctrl);

        let focus_ctrl = gtk4::EventControllerFocus::new();
        {
            let router = key_router.clone();
            let im = im_ctx.clone();
            focus_ctrl.connect_enter(move |_| {
                if router.borrow().mode() == KeyboardInputMode::SmartIme {
                    im.focus_in();
                }
            });
        }
        {
            let br = self.session.bridge().clone();
            let router = key_router;
            let im = im_ctx.clone();
            focus_ctrl.connect_leave(move |_| {
                let drained = router.borrow_mut().on_focus_lost();
                for evt in drained {
                    dispatch_key_wire_event(&br, evt);
                }
                im.reset();
                im.focus_out();
            });
        }
        overlay.add_controller(focus_ctrl);

        // 5. File Drag-and-Drop (`DropTarget` -> `openuu_send_file_blob`)
        let drop_target = gtk4::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        {
            let sess = self.session.clone();
            let mp = map_point;
            drop_target.connect_drop(move |_, val, x, y| {
                let Ok(file_list) = val.get::<gdk::FileList>() else {
                    return false;
                };
                let (wid, rx, ry) = mp(x, y);
                let mut sent_any = false;
                for gfile in file_list.files() {
                    if let Some(local_path) = gfile.path() {
                        if local_path.is_file() && sess.drop_file_to_window(wid, rx, ry, &local_path) {
                            sent_any = true;
                        }
                    }
                }
                sent_any
            });
        }
        overlay.add_controller(drop_target);
    }

    fn refresh_telemetry_labels(&self) {
        let badge = self.link_badge_text.borrow().clone();
        for pw in self.proxy_windows.borrow().values() {
            let tele = self.session.decoder_for(pw.window_id).telemetry();
            let codec = if tele.codec_name.is_empty() {
                "H.264"
            } else {
                &tele.codec_name
            };
            pw.telemetry_label.set_text(&format!(
                "{badge} · {codec} {}×{} · {}fps · {:.1}Mbps",
                tele.encoded_width, tele.encoded_height, tele.fps, tele.bitrate_mbps
            ));
        }
    }

    fn shutdown_proxy_windows(&self, flush_held_keys: bool) {
        let drained: Vec<ActiveProxyWindow> = self
            .proxy_windows
            .borrow_mut()
            .drain()
            .map(|(_, w)| w)
            .collect();
        let br = self.session.bridge();
        for pw in drained {
            let released = pw.key_router.borrow_mut().on_focus_lost();
            if flush_held_keys {
                for evt in released {
                    dispatch_key_wire_event(br, evt);
                }
            }
            pw.im_ctx.reset();
            pw.im_ctx.focus_out();
            pw.im_ctx.set_client_widget(None::<&gtk4::Widget>);
            pw.gtk_win.close();
        }
    }

    fn close_all(&self) {
        self.shutdown_proxy_windows(true);
        self.session.disconnect();
        self.library_win.close();
    }
}

fn dispatch_key_wire_event(br: &crate::bridge::CoreBridge, evt: KeyWireEvent) {
    let _ = br.send_key_event(
        evt.window_id,
        evt.cg_keycode,
        evt.is_down,
        evt.is_repeat,
        evt.modifiers,
    );
}

fn gdk_to_local_mods(state: gdk::ModifierType) -> LocalModifierState {
    LocalModifierState {
        shift: state.contains(gdk::ModifierType::SHIFT_MASK),
        ctrl: state.contains(gdk::ModifierType::CONTROL_MASK),
        alt: state.contains(gdk::ModifierType::ALT_MASK),
        super_meta: state.contains(gdk::ModifierType::SUPER_MASK)
            || state.contains(gdk::ModifierType::META_MASK),
    }
}

fn gdk_mods_to_wire(state: gdk::ModifierType, map_ctrl_to_mac_cmd: bool) -> u32 {
    let m = gdk_to_local_mods(state);
    build_client_modifiers(m.shift, m.ctrl, m.alt, m.super_meta, map_ctrl_to_mac_cmd)
}
