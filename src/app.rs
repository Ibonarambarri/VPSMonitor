//! The status item and its menu.

use crate::alerts::{Health, Notification, Source};
use crate::config::{self, Preferences, Profile};
use crate::coolify::Project;
use crate::meters::{Meter, Meters, MetersView, health_color, styled};
use crate::monitor::{Command, Monitor, State};
use crate::settings::SettingsWindow;
use crate::ssh;
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;
use objc2_user_notifications::*;
use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::c_void;
use std::time::Duration;

pub struct Ivars {
    status_item: OnceCell<Retained<NSStatusItem>>,
    menu: OnceCell<Retained<NSMenu>>,
    monitors: RefCell<Vec<Monitor>>,
    preferences: Cell<Preferences>,
    meters: RefCell<Vec<Retained<MetersView>>>,
    /// What the menu shows besides the meters; it is rebuilt only when this changes.
    layout: RefCell<Vec<ServerLayout>>,
    health: Cell<Option<Health>>,
    is_open: Cell<bool>,
    is_asleep: Cell<bool>,
    is_offline: Cell<bool>,
    settings: RefCell<Option<Retained<SettingsWindow>>>,
}

#[derive(Clone, Debug, PartialEq)]
struct ServerLayout {
    line_count: usize,
    /// Dashboard URL and projects, when Coolify is configured.
    coolify: Option<(String, Option<Vec<Project>>)>,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "VPSMonitorApp"]
    #[ivars = Ivars]
    pub struct App;

    unsafe impl NSObjectProtocol for App {}

    unsafe impl NSApplicationDelegate for App {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _notification: &NSNotification) {
            self.start();
        }
    }

    unsafe impl NSMenuDelegate for App {
        #[unsafe(method(menuWillOpen:))]
        fn menu_will_open(&self, _menu: &NSMenu) {
            self.ivars().is_open.set(true);
            self.send(Command::Live(true));
            self.refresh();
        }

        #[unsafe(method(menuDidClose:))]
        fn menu_did_close(&self, _menu: &NSMenu) {
            self.ivars().is_open.set(false);
            self.send(Command::Live(false));
        }
    }

    impl App {
        #[unsafe(method(openLink:))]
        fn open_link(&self, sender: &NSMenuItem) {
            let link = sender.representedObject().and_then(|o| o.downcast::<NSString>().ok());
            if let Some(url) = link.and_then(|l| NSURL::URLWithString(&l)) {
                NSWorkspace::sharedWorkspace().openURL(&url);
            }
        }

        #[unsafe(method(openSSH:))]
        fn open_ssh(&self, sender: &NSMenuItem) {
            let monitors = self.ivars().monitors.borrow();
            let Some(monitor) = monitors.get(sender.tag() as usize) else { return };
            let config = monitor.profile.configuration.clone();
            // The first time, macOS asks for permission and osascript waits for the answer.
            std::thread::spawn(move || {
                if let Err(error) = ssh::open_terminal(&config) {
                    on_main(move |app| app.show_error("No se pudo abrir la sesión SSH", &error));
                }
            });
        }

        #[unsafe(method(openSettings:))]
        fn open_settings(&self, _sender: Option<&AnyObject>) {
            self.show_settings();
        }

        #[unsafe(method(willSleep:))]
        fn will_sleep(&self, _notification: &NSNotification) {
            self.ivars().is_asleep.set(true);
            self.send(Command::Pause);
        }

        #[unsafe(method(didWake:))]
        fn did_wake(&self, _notification: &NSNotification) {
            self.ivars().is_asleep.set(false);
            self.resume(Duration::from_secs(5));
        }
    }
);

pub fn run() {
    let mtm = MainThreadMarker::new().expect("main runs on the main thread");
    let application = NSApplication::sharedApplication(mtm);
    application.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let app = App::alloc(mtm).set_ivars(Ivars {
        status_item: OnceCell::new(),
        menu: OnceCell::new(),
        monitors: RefCell::default(),
        preferences: Cell::new(config::load_preferences()),
        meters: RefCell::default(),
        layout: RefCell::default(),
        health: Cell::new(None),
        is_open: Cell::new(false),
        is_asleep: Cell::new(false),
        is_offline: Cell::new(false),
        settings: RefCell::default(),
    });
    let app: Retained<App> = unsafe { msg_send![super(app), init] };
    // The application keeps its delegate weakly; `app` lives until `run` returns.
    application.setDelegate(Some(ProtocolObject::from_ref(&*app)));
    application.run();
}

/// Runs `work` on the main thread, also while the menu is open.
fn on_main(work: impl FnOnce(&App) + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        let mtm = MainThreadMarker::new().expect("the main queue runs on the main thread");
        let delegate = NSApplication::sharedApplication(mtm).delegate();
        if let Some(app) = delegate.as_ref().and_then(|d| AsRef::<AnyObject>::as_ref(&**d).downcast_ref::<App>()) {
            work(app);
        }
    });
}

fn on_change(profile_id: &str, notifications: Vec<Notification>) {
    let id = profile_id.to_string();
    on_main(move |app| {
        app.notify(&id, notifications);
        app.refresh();
    });
}

impl App {
    fn start(&self) {
        let mtm = self.mtm();
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        menu.setDelegate(Some(ProtocolObject::from_ref(self)));
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        item.setMenu(Some(&menu));
        let _ = self.ivars().menu.set(menu);
        let _ = self.ivars().status_item.set(item);
        install_edit_menu(mtm);

        let profiles = config::load_profiles();
        let is_new = profiles.is_empty();
        *self.ivars().monitors.borrow_mut() = self.monitors(profiles);
        self.refresh();
        self.observe_system();
        if self.ivars().preferences.get().notifications {
            request_notifications();
        }
        if is_new {
            self.show_settings();
        }
    }

    #[cfg(debug_assertions)]
    fn monitors(&self, profiles: Vec<Profile>) -> Vec<Monitor> {
        // Sample data for screenshots: VPSMONITOR_DEMO=1 cargo run
        if std::env::var_os("VPSMONITOR_DEMO").is_some() { demo() } else { self.start_monitors(profiles) }
    }

    #[cfg(not(debug_assertions))]
    fn monitors(&self, profiles: Vec<Profile>) -> Vec<Monitor> {
        self.start_monitors(profiles)
    }

    fn start_monitors(&self, profiles: Vec<Profile>) -> Vec<Monitor> {
        profiles.into_iter().map(|p| Monitor::start(p, self.ivars().preferences.get(), self.is_paused(), on_change)).collect()
    }

    fn is_paused(&self) -> bool {
        self.ivars().is_asleep.get() || self.ivars().is_offline.get()
    }

    fn send(&self, command: Command) {
        self.ivars().monitors.borrow().iter().for_each(|m| m.send(command));
    }

    fn resume(&self, delay: Duration) {
        if !self.is_paused() {
            self.send(Command::Resume(delay));
        }
        self.refresh();
    }

    // Menu

    fn refresh(&self) {
        let ivars = self.ivars();
        let (mut layout, mut meters, mut health) = (Vec::new(), Vec::new(), Health::Unknown);
        for monitor in ivars.monitors.borrow().iter() {
            let state = monitor.state();
            health = health.max(state.health());
            // While the menu is closed only the icon matters.
            if ivars.is_open.get() {
                let server = describe_meters(&monitor.profile, &state, &ivars.preferences.get(), ivars.is_offline.get());
                layout.push(describe_layout(&monitor.profile, &state, server.line_count()));
                meters.push(server);
            }
        }
        if ivars.health.replace(Some(health)) != Some(health) {
            self.show_icon(health);
        }
        if !ivars.is_open.get() {
            return;
        }
        let is_current = *ivars.layout.borrow() == layout && ivars.menu.get().is_some_and(|m| m.numberOfItems() > 0);
        if is_current {
            for (view, meters) in ivars.meters.borrow().iter().zip(meters) {
                view.set(meters);
            }
        } else {
            self.build_menu(&layout, meters);
            *ivars.layout.borrow_mut() = layout;
        }
    }

    fn show_icon(&self, health: Health) {
        let (symbol, description) = match health {
            Health::Critical => ("xmark.octagon.fill", "VPS Monitor: problema crítico"),
            Health::Warning => ("exclamationmark.triangle.fill", "VPS Monitor: aviso"),
            Health::Healthy => ("server.rack", "VPS Monitor: todo correcto"),
            Health::Unknown => ("server.rack", "VPS Monitor: sin datos"),
        };
        if let Some(button) = self.ivars().status_item.get().and_then(|i| i.button(self.mtm())) {
            button.setImage(symbol_image(symbol, description, health_color(health).as_deref()).as_deref());
        }
    }

    fn build_menu(&self, layout: &[ServerLayout], meters: Vec<Meters>) {
        let mtm = self.mtm();
        let menu = self.ivars().menu.get().expect("the menu exists after launch");
        menu.removeAllItems();
        let mut views = Vec::new();
        for (server, meters) in layout.iter().zip(meters) {
            let view = MetersView::new(meters, mtm);
            let item = NSMenuItem::new(mtm);
            item.setView(Some(&view));
            menu.addItem(&item);
            views.push(view);
            if let Some((url, projects)) = &server.coolify {
                self.add_coolify(menu, url, projects.as_deref());
            }
            menu.addItem(&NSMenuItem::separatorItem(mtm));
        }
        *self.ivars().meters.borrow_mut() = views;

        let servers: Vec<(isize, String)> = (self.ivars().monitors.borrow().iter().enumerate())
            .filter(|(_, m)| !m.profile.configuration.host.trim().is_empty())
            .map(|(i, m)| (i as isize, m.profile.display_name().to_string()))
            .collect();
        if let [(index, _)] = servers[..] {
            let item = self.item("Abrir SSH", Some(sel!(openSSH:)));
            item.setTag(index);
            menu.addItem(&item);
        } else if !servers.is_empty() {
            let submenu = new_submenu(mtm);
            for (index, name) in servers {
                let item = self.item(&name, Some(sel!(openSSH:)));
                item.setTag(index);
                submenu.addItem(&item);
            }
            let item = self.item("Abrir SSH", None);
            item.setEnabled(true);
            item.setSubmenu(Some(&submenu));
            menu.addItem(&item);
        }
        let settings = self.item("Ajustes…", Some(sel!(openSettings:)));
        settings.setKeyEquivalent(ns_string!(","));
        menu.addItem(&settings);
        let quit = self.item("Salir", Some(sel!(terminate:)));
        unsafe { quit.setTarget(Some(&NSApplication::sharedApplication(mtm))) };
        quit.setKeyEquivalent(ns_string!("q"));
        menu.addItem(&quit);
    }

    fn add_coolify(&self, menu: &NSMenu, url: &str, projects: Option<&[Project]>) {
        let small = NSFont::systemFontOfSize_weight(11.0, unsafe { NSFontWeightSemibold });
        let title = match projects {
            None => "Coolify · cargando…".to_string(),
            Some([]) => "Coolify · sin recursos".to_string(),
            Some(projects) => {
                let total: usize = projects.iter().map(|p| p.resources.len()).sum();
                let running: usize = projects.iter().map(Project::running).sum();
                format!("Coolify · {running} de {total} en marcha")
            }
        };
        let header = self.link(&title, url);
        header.setAttributedTitle(Some(&styled(&title, &small, &NSColor::secondaryLabelColor())));
        menu.addItem(&header);

        for project in projects.unwrap_or_default() {
            let submenu = new_submenu(self.mtm());
            for resource in &project.resources {
                let item = self.link(&resource.name, resource.url.as_deref().unwrap_or(&project.url));
                let detail = if resource.health() == Health::Healthy { "" } else { resource.status_text() };
                item.setAttributedTitle(Some(&status_title(resource.health(), &resource.name, detail)));
                submenu.addItem(&item);
            }
            submenu.addItem(&NSMenuItem::separatorItem(self.mtm()));
            submenu.addItem(&self.link("Ver en Coolify", &project.url));

            let (running, total) = (project.running(), project.resources.len());
            let name = shorten(&project.name, 34);
            let item = self.item(&name, None);
            let detail = if running < total { format!("{running} de {total}") } else { String::new() };
            item.setAttributedTitle(Some(&status_title(project.health(), &name, &detail)));
            item.setEnabled(true);
            item.setSubmenu(Some(&submenu));
            menu.addItem(&item);
        }
    }

    fn item(&self, title: &str, action: Option<objc2::runtime::Sel>) -> Retained<NSMenuItem> {
        let mtm = self.mtm();
        let title = NSString::from_str(title);
        let item = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &title, action, ns_string!("")) };
        unsafe { item.setTarget(Some(self)) };
        item.setEnabled(action.is_some());
        item
    }

    fn link(&self, title: &str, url: &str) -> Retained<NSMenuItem> {
        let item = self.item(title, Some(sel!(openLink:)));
        unsafe { item.setRepresentedObject(Some(&NSString::from_str(url))) };
        item
    }

    // Settings

    fn show_settings(&self) {
        let window = self.ivars().settings.borrow().clone().filter(|w| w.is_visible());
        let window = window.unwrap_or_else(|| {
            let monitors = self.ivars().monitors.borrow();
            let servers = monitors.iter().map(|m| (m.profile.clone(), m.state().token.clone())).collect();
            SettingsWindow::new(servers, self.ivars().preferences.get(), self.retain(), self.mtm())
        });
        window.show();
        *self.ivars().settings.borrow_mut() = Some(window);
    }

    /// Applies new settings. A token is `None` when it did not change.
    pub fn apply(&self, servers: Vec<(Profile, Option<String>)>, preferences: Preferences) -> Result<(), String> {
        for (profile, token) in &servers {
            if let Some(token) = token {
                config::save_token(&profile.id, token)
                    .map_err(|e| format!("No se pudo guardar el token de {} en Keychain: {e}", profile.display_name()))?;
            }
        }
        let profiles: Vec<Profile> = servers.iter().map(|(p, _)| p.clone()).collect();
        config::save_profiles(&profiles);
        config::save_preferences(&preferences);

        let previous_preferences = self.ivars().preferences.replace(preferences);
        if preferences.notifications && !previous_preferences.notifications {
            request_notifications();
        }
        let mut monitors = self.ivars().monitors.borrow_mut();
        let mut previous: Vec<Monitor> = monitors.drain(..).collect();
        for (profile, token) in servers {
            let known = previous.iter().position(|m| m.profile.id == profile.id).map(|i| previous.remove(i));
            let is_same = |m: &Monitor| m.profile == profile && token.is_none() && preferences.interval == previous_preferences.interval;
            let monitor = known.filter(is_same);
            monitors.push(monitor.unwrap_or_else(|| Monitor::start(profile, preferences, self.is_paused(), on_change)));
        }
        previous.iter().for_each(|removed| config::delete_token(&removed.profile.id));
        drop(monitors);
        self.refresh();
        Ok(())
    }

    pub fn show_error(&self, title: &str, detail: &str) {
        let mtm = self.mtm();
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(detail));
        #[allow(deprecated)]
        NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
        alert.runModal();
    }

    // System

    fn notify(&self, profile_id: &str, notifications: Vec<Notification>) {
        if notifications.is_empty() || !self.ivars().preferences.get().notifications || !can_notify() {
            return;
        }
        let monitors = self.ivars().monitors.borrow();
        let Some(monitor) = monitors.iter().find(|m| m.profile.id == profile_id) else { return };
        let prefix = if monitors.len() > 1 { format!("{}: ", monitor.profile.display_name()) } else { String::new() };
        for notification in notifications {
            let content = UNMutableNotificationContent::new();
            content.setTitle(&NSString::from_str(&format!("{prefix}{}", notification.title)));
            content.setBody(&NSString::from_str(&notification.body));
            content.setSound(Some(&UNNotificationSound::defaultSound()));
            let id = NSUUID::new().UUIDString();
            let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
            UNUserNotificationCenter::currentNotificationCenter().addNotificationRequest_withCompletionHandler(&request, None);
        }
    }

    fn observe_system(&self) {
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        unsafe {
            center.addObserver_selector_name_object(self, sel!(willSleep:), Some(NSWorkspaceWillSleepNotification), None);
            center.addObserver_selector_name_object(self, sel!(didWake:), Some(NSWorkspaceDidWakeNotification), None);
        }
        watch_network(|offline| {
            on_main(move |app| {
                if app.ivars().is_offline.replace(offline) == offline {
                    return;
                }
                if offline {
                    // Without network every check would fail; don't blame the servers.
                    app.send(Command::Pause);
                    app.refresh();
                } else {
                    app.resume(Duration::from_secs(2));
                }
            });
        });
    }
}

fn describe_meters(profile: &Profile, state: &State, limits: &Preferences, offline: bool) -> Meters {
    let note = match (&state.metrics, &state.ssh_error) {
        _ if offline => "Mac sin conexión".into(),
        (_, Some(_)) => "sin respuesta".into(),
        (Some(metrics), None) => uptime_text(metrics.uptime),
        (None, None) if profile.configuration.host.trim().is_empty() => String::new(),
        (None, None) => "conectando…".into(),
    };
    let health = |value: f64, limit: f64| match () {
        _ if value < limit => Health::Healthy,
        _ if value >= 95.0 => Health::Critical,
        _ => Health::Warning,
    };
    let rows = match &state.metrics {
        None => Vec::new(),
        Some(metrics) => {
            let mut rows = vec![
                Meter {
                    label: "CPU",
                    percent: metrics.cpu,
                    detail: if metrics.cores == 1 { "1 núcleo".into() } else { format!("{} núcleos", metrics.cores) },
                    health: health(metrics.cpu.unwrap_or(0.0), limits.cpu_limit),
                },
                Meter {
                    label: "RAM",
                    percent: Some(metrics.memory()),
                    detail: gigabytes(metrics.memory_used, metrics.memory_total, 1024.0),
                    health: health(metrics.memory(), limits.memory_limit),
                },
            ];
            // Other disks only matter when they fill up, and then they raise an alert.
            rows.extend(metrics.root_disk().map(|disk| Meter {
                label: "Disco",
                percent: Some(disk.percent()),
                detail: gigabytes(disk.used, disk.used + disk.available, 1000.0),
                health: health(disk.percent(), limits.disk_limit),
            }));
            rows
        }
    };
    let mut problems: Vec<(Health, String)> = Vec::new();
    problems.extend(state.ssh_error.iter().map(|e| (Health::Critical, format!("SSH: {e}"))));
    let alerts = state.alerts.active.iter().filter(|a| a.source == Source::Metrics);
    problems.extend(alerts.map(|a| (a.health, format!("{}: {}", a.title, a.detail))));
    problems.extend(state.coolify_error.iter().map(|e| (Health::Warning, format!("Coolify: {e}"))));
    Meters { name: profile.display_name().into(), note, rows, problems }
}

fn describe_layout(profile: &Profile, state: &State, line_count: usize) -> ServerLayout {
    let url = profile.configuration.coolify_url.trim();
    let has_coolify = !url.is_empty() && (state.projects.is_some() || state.coolify_error.is_none());
    ServerLayout { line_count, coolify: has_coolify.then(|| (url.into(), state.projects.clone())) }
}

fn uptime_text(seconds: f64) -> String {
    let hours = (seconds / 3600.0) as u64;
    match hours {
        0 => "recién encendido".into(),
        1..48 => format!("encendido {hours} h"),
        _ => format!("encendido {} d", hours / 24),
    }
}

fn gigabytes(used: f64, total: f64, unit: f64) -> String {
    let number = |bytes: f64| {
        let value = bytes / unit.powi(3);
        let text = if value < 100.0 { format!("{value:.1}") } else { format!("{value:.0}") };
        text.replace('.', ",")
    };
    format!("{} / {} GB", number(used), number(total))
}

fn shorten(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit { text.into() } else { text.chars().take(limit - 1).chain(['…']).collect() }
}

fn new_submenu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    menu
}

/// The status symbol is part of the text because recent macOS versions hide menu item images.
fn status_title(health: Health, title: &str, detail: &str) -> Retained<NSAttributedString> {
    let font = NSFont::menuFontOfSize(0.0);
    let text = NSMutableAttributedString::new();
    if let Some(image) = health_image(health) {
        let attachment = NSTextAttachment::new();
        let size = image.size();
        // Centered on the capital letters.
        let origin = NSPoint::new(0.0, (font.capHeight() - size.height) / 2.0);
        attachment.setBounds(NSRect::new(origin, size));
        attachment.setImage(Some(&image));
        text.appendAttributedString(&NSAttributedString::attributedStringWithAttachment(&attachment));
    }
    text.appendAttributedString(&styled(&format!("  {title}"), &font, &NSColor::labelColor()));
    text.appendAttributedString(&styled(&format!("  {detail}"), &font, &NSColor::secondaryLabelColor()));
    Retained::into_super(text)
}

fn health_image(health: Health) -> Option<Retained<NSImage>> {
    match health {
        Health::Critical => symbol_image("xmark.circle.fill", "con problemas", Some(&NSColor::systemRedColor())),
        Health::Warning => symbol_image("exclamationmark.triangle.fill", "aviso", Some(&NSColor::systemOrangeColor())),
        Health::Healthy => symbol_image("checkmark.circle.fill", "en marcha", Some(&NSColor::systemGreenColor())),
        Health::Unknown => symbol_image("questionmark.circle", "estado desconocido", Some(&NSColor::secondaryLabelColor())),
    }
}

/// Without a color the image is a template, so the system tints it.
fn symbol_image(name: &str, description: &str, color: Option<&NSColor>) -> Option<Retained<NSImage>> {
    let (name, description) = (NSString::from_str(name), NSString::from_str(description));
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(&name, Some(&description))?;
    let Some(color) = color else { return Some(image) };
    // One palette color would also fill the mark inside the shape.
    let hierarchical = NSImageSymbolConfiguration::configurationWithPaletteColors(&NSArray::from_slice(&[&*NSColor::whiteColor(), color]));
    let single = NSImageSymbolConfiguration::configurationWithPaletteColors(&NSArray::from_slice(&[color]));
    image.imageWithSymbolConfiguration(if name.to_string().ends_with(".fill") { &hierarchical } else { &single })
}

/// Menu bar agents have no visible menu, but text fields need one for ⌘C, ⌘V and friends.
fn install_edit_menu(mtm: MainThreadMarker) {
    let edit = NSMenu::new(mtm);
    for (title, action, key) in [
        ("Deshacer", sel!(undo:), "z"),
        ("Cortar", sel!(cut:), "x"),
        ("Copiar", sel!(copy:), "c"),
        ("Pegar", sel!(paste:), "v"),
        ("Seleccionar todo", sel!(selectAll:), "a"),
        ("Cerrar", sel!(performClose:), "w"),
    ] {
        unsafe { edit.addItemWithTitle_action_keyEquivalent(&NSString::from_str(title), Some(action), &NSString::from_str(key)) };
    }
    let item = NSMenuItem::new(mtm);
    item.setSubmenu(Some(&edit));
    let main = NSMenu::new(mtm);
    main.addItem(&item);
    NSApplication::sharedApplication(mtm).setMainMenu(Some(&main));
}

/// The notification center raises an exception outside an app bundle (`cargo run`).
fn can_notify() -> bool {
    let bundle = NSBundle::mainBundle();
    bundle.bundleIdentifier().is_some() && bundle.bundlePath().to_string().ends_with(".app")
}

fn request_notifications() {
    if can_notify() {
        let options = UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound;
        let done = RcBlock::new(|_granted, _error| {});
        UNUserNotificationCenter::currentNotificationCenter().requestAuthorizationWithOptions_completionHandler(options, &done);
    }
}

#[link(name = "Network", kind = "framework")]
unsafe extern "C" {
    fn nw_path_monitor_create() -> *mut c_void;
    fn nw_path_monitor_set_update_handler(monitor: *mut c_void, handler: &block2::DynBlock<dyn Fn(*mut c_void)>);
    fn nw_path_monitor_set_queue(monitor: *mut c_void, queue: &DispatchQueue);
    fn nw_path_monitor_start(monitor: *mut c_void);
    fn nw_path_get_status(path: *mut c_void) -> i32;
}

/// Calls `changed(offline)` now and whenever the network changes. The monitor lives as long as the app.
fn watch_network(changed: fn(bool)) {
    const SATISFIED: i32 = 1;
    let handler = RcBlock::new(move |path| changed(unsafe { nw_path_get_status(path) } != SATISFIED));
    unsafe {
        let monitor = nw_path_monitor_create();
        nw_path_monitor_set_update_handler(monitor, &handler);
        nw_path_monitor_set_queue(monitor, DispatchQueue::main());
        nw_path_monitor_start(monitor);
    }
}

#[cfg(debug_assertions)]
fn demo() -> Vec<Monitor> {
    use crate::coolify::Resource;
    let resource = |name: &str, status: &str| Resource { id: name.into(), name: name.into(), status: status.into(), url: None };
    let project = |name: &str, resources: &[(&str, &str)]| Project {
        name: name.into(),
        url: "https://coolify.example.com".into(),
        resources: resources.iter().map(|(n, s)| resource(n, s)).collect(),
    };
    let server = |name: &str, first: &str, second: &str, projects: Vec<Project>| {
        let mut profile = Profile::new(name);
        profile.configuration.host = "vps.example.com".into();
        profile.configuration.coolify_url = "https://coolify.example.com".into();
        let mut state = State { projects: Some(projects), ..State::default() };
        let mut metrics = crate::metrics::Metrics::default();
        for sample in [first, second] {
            metrics.update(sample).expect("valid sample");
        }
        let now = std::time::Instant::now();
        let candidates = state.alerts.for_metrics(&metrics, &Preferences::default());
        state.alerts.update(Source::Metrics, candidates, now);
        let resources = crate::alerts::for_projects(state.projects.as_deref().unwrap_or_default());
        state.alerts.update(Source::Resources, resources, now);
        state.metrics = Some(metrics);
        Monitor::with_state(profile, state)
    };
    vec![
        server(
            "Producción",
            "STAT= 0 0 0 0\nCORES=6\nMEM=12247536 6800000\n",
            "STAT= 22 0 0 78\nCORES=6\nMEM=12247536 6800000\nUPTIME=7400000\nFULL=1\nDISK=a|88140000000|104550000000|/\n",
            vec![
                project("Blog", &[("ghost", "running:healthy"), ("mysql", "running:healthy")]),
                project("Tienda", &[("api", "running:healthy"), ("postgres", "running:healthy"), ("web", "exited:unhealthy")]),
            ],
        ),
        server(
            "Pruebas",
            "STAT= 0 0 0 0\nCORES=2\nMEM=4013000 2800000\n",
            "STAT= 6 0 0 94\nCORES=2\nMEM=4013000 2800000\nUPTIME=90000\nFULL=1\nDISK=a|35200000000|4800000000|/\n",
            vec![project("Laboratorio", &[("n8n", "running:healthy")])],
        ),
    ]
}
