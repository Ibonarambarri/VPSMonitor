//! The settings window.

use crate::app::App;
use crate::config::{INTERVALS, Preferences, Profile};
use crate::ssh;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell, RefCell};

const TERMINALS: [(&str, &str); 3] = [("appleTerminal", "Terminal"), ("ghostty", "Ghostty"), ("warp", "Warp")];

struct Draft {
    profile: Profile,
    /// As stored, when known.
    saved_token: Option<String>,
    token: String,
}

pub struct Ivars {
    app: Retained<App>,
    window: Retained<NSWindow>,
    servers: Retained<NSPopUpButton>,
    remove: Retained<NSButton>,
    name: Retained<NSTextField>,
    host: Retained<NSTextField>,
    user: Retained<NSTextField>,
    port: Retained<NSTextField>,
    key: Retained<NSTextField>,
    terminal: Retained<NSPopUpButton>,
    coolify: Retained<NSTextField>,
    token: Retained<NSSecureTextField>,
    interval: Retained<NSPopUpButton>,
    notifications: Retained<NSButton>,
    preferences: Preferences,
    drafts: RefCell<Vec<Draft>>,
    selected: Cell<usize>,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "VPSSettings"]
    #[ivars = Ivars]
    pub struct SettingsWindow;

    impl SettingsWindow {
        #[unsafe(method(selectServer:))]
        fn select_server(&self, _sender: &AnyObject) {
            let index = self.ivars().servers.indexOfSelectedItem().max(0) as usize;
            self.read_fields();
            self.ivars().selected.set(index);
            self.show_fields();
        }

        #[unsafe(method(addServer:))]
        fn add_server(&self, _sender: &AnyObject) {
            self.read_fields();
            let mut drafts = self.ivars().drafts.borrow_mut();
            drafts.push(Draft::new());
            self.ivars().selected.set(drafts.len() - 1);
            drop(drafts);
            self.show_fields();
        }

        #[unsafe(method(removeServer:))]
        fn remove_server(&self, _sender: &AnyObject) {
            let mut drafts = self.ivars().drafts.borrow_mut();
            drafts.remove(self.ivars().selected.get());
            if drafts.is_empty() {
                drafts.push(Draft::new());
            }
            self.ivars().selected.set(self.ivars().selected.get().min(drafts.len() - 1));
            drop(drafts);
            self.show_fields();
        }

        #[unsafe(method(save:))]
        fn save(&self, _sender: &AnyObject) {
            if let Err(error) = self.apply() {
                self.ivars().app.show_error("No se han guardado los ajustes", &error);
            } else {
                self.ivars().window.close();
            }
        }
    }
);

impl Draft {
    fn new() -> Draft {
        Draft { profile: Profile::new("Nuevo VPS"), saved_token: Some(String::new()), token: String::new() }
    }
}

impl SettingsWindow {
    pub fn new(
        servers: Vec<(Profile, Option<String>)>,
        preferences: Preferences,
        app: Retained<App>,
        mtm: MainThreadMarker,
    ) -> Retained<Self> {
        let mut drafts: Vec<Draft> = servers
            .into_iter()
            .map(|(profile, saved_token)| Draft { profile, token: saved_token.clone().unwrap_or_default(), saved_token })
            .collect();
        if drafts.is_empty() {
            drafts.push(Draft::new());
        }
        let field = |placeholder: &str| {
            let field = NSTextField::textFieldWithString(ns_string!(""), mtm);
            field.setPlaceholderString(Some(&NSString::from_str(placeholder)));
            field
        };
        let token = NSSecureTextField::new(mtm);
        token.setPlaceholderString(Some(ns_string!("Token de solo lectura")));
        let interval = popup(INTERVALS.iter().map(|(_, title)| *title), mtm);
        interval.selectItemAtIndex(INTERVALS.iter().position(|(i, _)| *i == preferences.interval).unwrap_or(1) as isize);
        let notifications =
            unsafe { NSButton::checkboxWithTitle_target_action(ns_string!("Avisarme cuando algo falle"), None, None, mtm) };
        notifications.setState(if preferences.notifications { NSControlStateValueOn } else { NSControlStateValueOff });
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::ZERO, NSSize::new(460.0, 400.0)),
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(ns_string!("Ajustes de VPS Monitor"));

        let button = |title: &str, action| unsafe {
            NSButton::buttonWithTitle_target_action(&NSString::from_str(title), None, Some(action), mtm)
        };
        let this = Self::alloc(mtm).set_ivars(Ivars {
            app,
            window,
            servers: popup([], mtm),
            remove: button("Eliminar", sel!(removeServer:)),
            name: field("Mi VPS"),
            host: field("vps.example.com"),
            user: field("root"),
            port: field("22"),
            key: field("~/.ssh/id_ed25519"),
            terminal: popup(TERMINALS.iter().map(|(_, title)| *title), mtm),
            coolify: field("https://coolify.example.com (opcional)"),
            token,
            interval,
            notifications,
            preferences,
            drafts: RefCell::new(drafts),
            selected: Cell::new(0),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.lay_out(button("Añadir", sel!(addServer:)), button("Guardar", sel!(save:)), mtm);
        this.show_fields();
        this
    }

    pub fn show(&self) {
        #[allow(deprecated)]
        NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
        self.ivars().window.makeKeyAndOrderFront(None);
    }

    pub fn is_visible(&self) -> bool {
        self.ivars().window.isVisible()
    }

    fn lay_out(&self, add: Retained<NSButton>, save: Retained<NSButton>, mtm: MainThreadMarker) {
        let ivars = self.ivars();
        unsafe {
            for button in [&add, &save, &ivars.remove] {
                button.setTarget(Some(self));
            }
            ivars.servers.setTarget(Some(self));
            ivars.servers.setAction(Some(sel!(selectServer:)));
        }
        save.setKeyEquivalent(ns_string!("\r"));

        let row = |views: &[&NSView]| {
            let stack = NSStackView::stackViewWithViews(&NSArray::from_slice(views), mtm);
            stack.setSpacing(8.0);
            stack
        };
        let label = |text: &str| NSTextField::labelWithString(&NSString::from_str(text), mtm);
        let gap = || NSView::new(mtm);
        let port_label = label("Puerto");
        let rows: [(&str, Retained<NSView>); 12] = [
            ("VPS", Retained::into_super(row(&[&ivars.servers, &add, &ivars.remove]))),
            ("", gap()),
            ("Nombre", upcast(&ivars.name)),
            ("Host o IP", upcast(&ivars.host)),
            ("Usuario", Retained::into_super(row(&[&ivars.user, &port_label, &ivars.port]))),
            ("Clave SSH", upcast(&ivars.key)),
            ("Abrir SSH en", upcast(&ivars.terminal)),
            ("Coolify", upcast(&ivars.coolify)),
            ("Token", upcast(&ivars.token)),
            ("", gap()),
            ("Comprobar cada", upcast(&ivars.interval)),
            ("Notificaciones", upcast(&ivars.notifications)),
        ];
        let cells: Vec<Retained<NSArray<NSView>>> = rows
            .iter()
            .map(|(title, view)| NSArray::from_retained_slice(&[upcast(&label(title)), view.clone()]))
            .collect();
        let grid = NSGridView::gridViewWithViews(&NSArray::from_retained_slice(&cells), mtm);
        grid.setRowSpacing(9.0);
        grid.setColumnSpacing(10.0);
        grid.setRowAlignment(NSGridRowAlignment::FirstBaseline);
        grid.columnAtIndex(0).setXPlacement(NSGridCellPlacement::Trailing);
        for (index, (title, _)) in rows.iter().enumerate() {
            if title.is_empty() {
                let row = grid.rowAtIndex(index as isize);
                row.setRowAlignment(NSGridRowAlignment::None);
                row.setHeight(4.0);
            }
        }
        ivars.port.widthAnchor().constraintEqualToConstant(64.0).setActive(true);
        for field in [&ivars.name, &ivars.host, &ivars.key, &ivars.coolify] {
            field.widthAnchor().constraintEqualToConstant(300.0).setActive(true);
        }
        ivars.token.widthAnchor().constraintEqualToConstant(300.0).setActive(true);
        ivars.servers.widthAnchor().constraintLessThanOrEqualToConstant(150.0).setActive(true);

        let content = NSStackView::stackViewWithViews(&NSArray::from_slice(&[&*upcast(&grid), &*upcast(&save)]), mtm);
        content.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
        content.setAlignment(NSLayoutAttribute::Trailing);
        content.setSpacing(18.0);
        content.setTranslatesAutoresizingMaskIntoConstraints(false);
        let container = NSView::new(mtm);
        container.addSubview(&content);
        for constraint in [
            content.topAnchor().constraintEqualToAnchor_constant(&container.topAnchor(), 20.0),
            content.leadingAnchor().constraintEqualToAnchor_constant(&container.leadingAnchor(), 20.0),
            container.bottomAnchor().constraintEqualToAnchor_constant(&content.bottomAnchor(), 20.0),
            container.trailingAnchor().constraintEqualToAnchor_constant(&content.trailingAnchor(), 20.0),
        ] {
            constraint.setActive(true);
        }
        ivars.window.setContentView(Some(&container));
        ivars.window.setContentSize(container.fittingSize());
        ivars.window.center();
    }

    /// Shows the selected server.
    fn show_fields(&self) {
        let ivars = self.ivars();
        let drafts = ivars.drafts.borrow();
        let set = |field: &NSTextField, value: &str| field.setStringValue(&NSString::from_str(value));
        ivars.servers.removeAllItems();
        for draft in drafts.iter() {
            // Through the menu, because addItemWithTitle removes repeated titles.
            let item = NSMenuItem::new(self.mtm());
            item.setTitle(&NSString::from_str(draft.profile.display_name()));
            if let Some(menu) = ivars.servers.menu() {
                menu.addItem(&item);
            }
        }
        ivars.servers.selectItemAtIndex(ivars.selected.get() as isize);

        let draft = &drafts[ivars.selected.get()];
        let config = &draft.profile.configuration;
        set(&ivars.name, &draft.profile.name);
        set(&ivars.host, &config.host);
        set(&ivars.user, &config.user);
        set(&ivars.port, &config.port);
        set(&ivars.key, &config.key_path);
        set(&ivars.coolify, &config.coolify_url);
        set(&ivars.token, &draft.token);
        ivars.terminal.selectItemAtIndex(TERMINALS.iter().position(|(id, _)| *id == config.terminal).unwrap_or(0) as isize);
    }

    /// Keeps what was typed for the selected server.
    fn read_fields(&self) {
        let ivars = self.ivars();
        let mut drafts = ivars.drafts.borrow_mut();
        let draft = &mut drafts[ivars.selected.get()];
        let text = |field: &NSTextField| field.stringValue().to_string().trim().to_string();
        draft.profile.name = text(&ivars.name);
        draft.token = text(&ivars.token);
        let config = &mut draft.profile.configuration;
        config.host = text(&ivars.host);
        config.user = text(&ivars.user);
        config.port = text(&ivars.port);
        config.key_path = text(&ivars.key);
        config.coolify_url = text(&ivars.coolify);
        config.terminal = TERMINALS[ivars.terminal.indexOfSelectedItem().max(0) as usize].0.into();
    }

    fn apply(&self) -> Result<(), String> {
        self.read_fields();
        let ivars = self.ivars();
        let drafts = ivars.drafts.borrow();
        for draft in drafts.iter().filter(|d| !d.profile.configuration.host.is_empty()) {
            ssh::arguments(&draft.profile.configuration).map_err(|e| format!("{}: {e}", draft.profile.display_name()))?;
        }
        let servers = drafts
            .iter()
            .filter(|d| !d.profile.configuration.host.is_empty() || !d.profile.configuration.coolify_url.is_empty())
            .map(|draft| {
                // An empty field says nothing when the stored token could not be read.
                let changed = draft.token != draft.saved_token.clone().unwrap_or_default();
                (draft.profile.clone(), changed.then(|| draft.token.clone()))
            })
            .collect();
        let preferences = Preferences {
            interval: INTERVALS[ivars.interval.indexOfSelectedItem().max(0) as usize].0,
            notifications: ivars.notifications.state() == NSControlStateValueOn,
            ..ivars.preferences
        };
        ivars.app.apply(servers, preferences)
    }
}

fn popup<'a>(titles: impl IntoIterator<Item = &'a str>, mtm: MainThreadMarker) -> Retained<NSPopUpButton> {
    let popup = NSPopUpButton::new(mtm);
    titles.into_iter().for_each(|title| popup.addItemWithTitle(&NSString::from_str(title)));
    popup
}

fn upcast<T: Message + AsRef<NSView>>(view: &Retained<T>) -> Retained<NSView> {
    T::as_ref(view).retain()
}
