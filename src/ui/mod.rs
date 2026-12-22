//! The app's windows, menus and menu-bar item. Everything shown is brought up to date from the state by `refresh`,
//! which runs at most once per pass of the main run loop, however much has changed.

mod analysis;
mod calibration;
mod dashboard;
mod form;
mod kit;
mod plot;
mod settings;

use crate::main_queue::{on_main, on_main_after};
use crate::state::{self, act, AppState};
use analysis::Choices;
use block2::RcBlock;
use calibration::Sheet;
use dashboard::Dashboard;
use kit::{mtm, ns, rect, Action, Target};
use objc2::rc::Retained;
use objc2::runtime::{ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, ClassType, MainThreadOnly};
use objc2_app_kit::*;
use objc2_foundation::*;
use objc2_uniform_type_identifiers::{UTTypeAudio, UTTypeFolder, UTTypeWAV};
use settings::{Pane, SettingsWindow};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;

const MAIN: &str = "BRIR Convolver";

struct MainWindow {
    window: Retained<NSWindow>,
    dashboard: Dashboard,
}

/// The menu items that show the state.
struct Checks {
    enabled: Retained<NSMenuItem>,
    bypass: Retained<NSMenuItem>,
}
impl Checks {
    fn update(&self, s: &AppState) {
        self.enabled.setState(s.enabled as isize);
        self.bypass.setState(s.bypass as isize);
        self.bypass.setEnabled(s.enabled);
    }
}

struct MenuBarItem {
    item: Retained<NSStatusItem>,
    icon: &'static str,
    checks: Checks,
    status: Retained<NSMenuItem>,
}

struct Ui {
    delegate: Retained<Delegate>,
    menu_bar: MenuBarItem,
    /// The Audio menu's items.
    checks: Checks,
    /// What the menu items do.
    _targets: Vec<Retained<Target>>,
    main: Option<MainWindow>,
    settings: Option<SettingsWindow>,
    /// The sheet that sets straight ahead, and the window it is on.
    sheet: Option<(Sheet, Retained<NSWindow>)>,
    /// What the analysis showed when the main window was last closed.
    choices: Option<Choices>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static REFRESH_PENDING: Cell<bool> = const { Cell::new(false) };
    static HIDDEN_TOO: Cell<bool> = const { Cell::new(false) };
}

/// Use the interface, unless it is being changed at the moment.
fn with_ui(f: impl FnOnce(&mut Ui)) -> bool {
    UI.with(|cell| match cell.try_borrow_mut() {
        Ok(mut ui) => ui.as_mut().map(f).is_some(),
        Err(_) => false,
    })
}
/// Use the main window, if it is open; returns whether it was.
fn with_main(f: impl FnOnce(&mut MainWindow)) -> bool {
    let mut found = false;
    with_ui(|ui| found = ui.main.as_mut().map(f).is_some());
    found
}
/// Use the Settings window, if it is open; returns whether it was.
fn with_settings(f: impl FnOnce(&mut SettingsWindow)) -> bool {
    let mut found = false;
    with_ui(|ui| found = ui.settings.as_mut().map(f).is_some());
    found
}

/// Something shown may have changed.
pub fn changed() {
    HIDDEN_TOO.set(true);
    readings_changed()
}
/// Only readings that change all the time did: windows nobody can see needn't follow.
pub fn readings_changed() {
    if !REFRESH_PENDING.replace(true) {
        on_main(|| {
            REFRESH_PENDING.set(false);
            if state::with(refresh).is_none() {
                on_main_after(0.05, readings_changed); // the state is being changed: look again afterwards
            }
        })
    }
}

fn refresh(s: &AppState) {
    let hidden_too = HIDDEN_TOO.take();
    let visible = |w: &NSWindow| hidden_too || w.occlusionState().contains(NSWindowOcclusionState::Visible);
    with_ui(|ui| {
        ui.menu_bar.update(s);
        ui.checks.update(s);
        if let Some(main) = ui.main.as_mut().filter(|m| visible(&m.window)) {
            main.dashboard.update(s);
        }
        if let Some(settings) = ui.settings.as_mut().filter(|w| visible(&w.window)) {
            settings.update(s);
        }
        ui.update_sheet(s);
    });
}

impl Ui {
    /// Show, update or take away the sheet that sets straight ahead. It goes on Settings when that is where it was
    /// asked for, and on the main window otherwise.
    fn update_sheet(&mut self, s: &AppState) {
        let wanted = s.head.calibration_visible;
        match &mut self.sheet {
            Some((sheet, _)) if wanted => sheet.update(&s.head),
            Some((sheet, host)) => {
                host.endSheet(&sheet.window);
                self.sheet = None;
            }
            None if wanted => {
                let settings = self.settings.as_ref().map(|w| &w.window).filter(|w| w.isKeyWindow());
                let Some(host) = settings.or(self.main.as_ref().map(|m| &m.window)).cloned() else {
                    return on_main(|| act(|s| s.head.cancel_calibration()));
                };
                let sheet = Sheet::new(&s.head);
                host.beginSheet_completionHandler(&sheet.window, None);
                self.sheet = Some((sheet, host));
            }
            None => {}
        }
    }
}

// MARK: Windows

fn new_window(title: &str, size: NSSize, min: NSSize, autosave: &str, style: NSWindowStyleMask) -> Retained<NSWindow> {
    let style = style
        | NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;
    // SAFETY: the window's initialiser; it is kept by reference counting, not released on closing.
    let w = unsafe {
        let content = rect(0.0, 0.0, size.width, size.height);
        let w = NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm()),
            content,
            style,
            NSBackingStoreType::Buffered,
            false,
        );
        w.setReleasedWhenClosed(false);
        w
    };
    w.setTitle(&ns(title));
    w.setContentMinSize(min);
    w.setExcludedFromWindowsMenu(true); // the Window menu always lists both
    w.center();
    w.setFrameUsingName(&ns(autosave));
    w.setFrameAutosaveName(&ns(autosave));
    w
}

/// The app is in the Dock and the ⌘Tab switcher only while it has a window, minimized or not. Without one it carries on
/// behind its menu-bar icon.
fn update_dock() {
    with_ui(|ui| {
        let app = NSApplication::sharedApplication(mtm());
        let policy = if ui.main.is_some() || ui.settings.is_some() {
            NSApplicationActivationPolicy::Regular
        } else {
            NSApplicationActivationPolicy::Accessory
        };
        if app.activationPolicy() != policy {
            app.setActivationPolicy(policy);
        }
    });
}

pub fn open_main() {
    let mut window = None;
    with_ui(|ui| {
        if ui.main.is_none() {
            let size = NSSize::new(1180.0, 780.0);
            let w = new_window(MAIN, size, dashboard::MIN_SIZE, "dashboard", NSWindowStyleMask::empty());
            w.setDelegate(Some(ProtocolObject::from_ref(&*ui.delegate)));
            let dashboard = Dashboard::new(ui.choices.take().unwrap_or_else(Choices::new));
            w.setContentView(Some(&dashboard.view));
            ui.main = Some(MainWindow { window: w, dashboard });
        }
        window = ui.main.as_ref().map(|m| m.window.clone());
    });
    act(|s| s.want_analysis(true));
    update_dock(); // before the window shows, or it can end up behind other apps' windows
    if let Some(w) = window {
        w.makeKeyAndOrderFront(None);
    }
}

/// Open Settings at a pane.
pub fn open_settings(pane: Pane) {
    let mut window = None;
    with_ui(|ui| {
        match &mut ui.settings {
            Some(w) => w.show(pane),
            None => {
                let w = SettingsWindow::new(pane);
                w.window.setDelegate(Some(ProtocolObject::from_ref(&*ui.delegate)));
                ui.settings = Some(w);
            }
        }
        window = ui.settings.as_ref().map(|w| w.window.clone());
    });
    act(AppState::refresh_launch_at_login);
    state::with(|s| with_settings(|w| w.update(s)));
    update_dock();
    if let Some(w) = window {
        w.makeKeyAndOrderFront(None);
    }
}

/// Windows are taken apart when they close, and made anew when they open.
fn window_closed(w: &NSWindow) {
    let is = |other: &NSWindow| std::ptr::eq(w, other);
    with_ui(|ui| {
        if ui.sheet.as_ref().is_some_and(|(_, host)| is(host)) {
            on_main(|| act(|s| s.head.cancel_calibration()));
        }
        if let Some(m) = ui.main.take_if(|m| is(&m.window)) {
            ui.choices = Some(m.dashboard.analysis.choices());
            on_main(|| act(|s| s.want_analysis(false)));
            later_drop(m);
        }
        if let Some(settings) = ui.settings.take_if(|s| is(&s.window)) {
            later_drop(settings);
        }
    });
    on_main(update_dock); // once the window is gone, unless another has opened by then
}
/// Drop once AppKit has finished closing the window.
fn later_drop<T: 'static>(x: T) {
    thread_local! {
        static CLOSED: RefCell<Vec<Box<dyn std::any::Any>>> = const { RefCell::new(vec![]) };
    }
    CLOSED.with_borrow_mut(|c| c.push(Box::new(x)));
    on_main(|| drop(CLOSED.take()));
}

fn choose_brir() {
    open_main();
    let mut window = None;
    with_ui(|ui| window = ui.main.as_ref().map(|m| m.window.clone()));
    let Some(window) = window else { return };
    // Not `NSOpenPanel::openPanel`, which panics on nil: the panel comes from another process, which may not answer.
    // SAFETY: the method takes no arguments and returns an autoreleased panel; Option allows for nil.
    let panel: Option<Retained<NSOpenPanel>> = unsafe { msg_send![NSOpenPanel::class(), openPanel] };
    let Some(panel) = panel else {
        return act(|s| {
            s.last_error = Some("macOS couldn't open the file chooser. Drop the BRIR on this window instead.".into())
        });
    };
    panel.setCanChooseDirectories(true);
    panel.setCanChooseFiles(true);
    panel.setAllowsMultipleSelection(false);
    // SAFETY: constants exported by the framework, and a property of every open panel.
    unsafe {
        let types = NSArray::from_slice(&[UTTypeWAV, UTTypeAudio, UTTypeFolder]);
        let _: () = msg_send![&panel, setAllowedContentTypes: &*types];
    }
    let chosen = panel.clone();
    let done = RcBlock::new(move |response: NSModalResponse| {
        if response != NSModalResponseOK {
            return;
        }
        if let Some(path) = chosen.URL().and_then(|u| u.path()) {
            let path = PathBuf::from(path.to_string());
            act(move |s| s.load_ir(&path, false));
        }
    });
    panel.beginSheetModalForWindow_completionHandler(&window, &done);
}

// MARK: Menus

struct MenuBuilder {
    targets: Vec<Retained<Target>>,
}
impl MenuBuilder {
    fn menu(&self, title: &str) -> Retained<NSMenu> {
        NSMenu::initWithTitle(NSMenu::alloc(mtm()), &ns(title))
    }
    fn item(&self, menu: &NSMenu, title: &str, action: Option<Sel>, key: &str) -> Retained<NSMenuItem> {
        // SAFETY: the selectors used are actions of AppKit's responders.
        unsafe { menu.addItemWithTitle_action_keyEquivalent(&ns(title), action, &ns(key)) }
    }
    /// An item that calls `f`.
    fn call(&mut self, menu: &NSMenu, title: &str, f: fn(), key: &str) -> Retained<NSMenuItem> {
        let i = self.item(menu, title, Some(sel!(fire:)), key);
        let t = Target::new();
        t.set(Action::Click(f));
        // SAFETY: `fire:` takes the sender, and the target lives as long as the app.
        unsafe { i.setTarget(Some(&t)) };
        self.targets.push(t);
        i
    }
    fn separator(&self, menu: &NSMenu) {
        menu.addItem(&NSMenuItem::separatorItem(mtm()));
    }

    fn main_menu(&mut self, app: &NSApplication) -> Checks {
        let bar = self.menu("");
        let submenu = |title: &str, m: &NSMenu| {
            // SAFETY: an item without an action.
            let i = unsafe { bar.addItemWithTitle_action_keyEquivalent(&ns(title), None, &ns("")) };
            i.setSubmenu(Some(m));
        };
        let option = NSEventModifierFlags::Option | NSEventModifierFlags::Command;

        let m = self.menu(MAIN);
        self.item(&m, "About BRIR Convolver", Some(sel!(orderFrontStandardAboutPanel:)), "");
        self.separator(&m);
        self.call(&m, "Settings…", || open_settings(Pane::last()), ",");
        self.separator(&m);
        let services = self.menu("Services");
        self.item(&m, "Services", None, "").setSubmenu(Some(&services));
        app.setServicesMenu(Some(&services));
        self.separator(&m);
        self.item(&m, "Hide BRIR Convolver", Some(sel!(hide:)), "h");
        self.item(&m, "Hide Others", Some(sel!(hideOtherApplications:)), "h").setKeyEquivalentModifierMask(option);
        self.item(&m, "Show All", Some(sel!(unhideAllApplications:)), "");
        self.separator(&m);
        self.item(&m, "Quit BRIR Convolver", Some(sel!(terminate:)), "q");
        submenu(MAIN, &m);

        let m = self.menu("File");
        self.call(&m, "Open BRIR…", choose_brir, "o");
        self.separator(&m);
        self.item(&m, "Close", Some(sel!(performClose:)), "w");
        submenu("File", &m);

        let m = self.menu("Edit");
        self.item(&m, "Undo", Some(sel!(undo:)), "z");
        self.item(&m, "Redo", Some(sel!(redo:)), "Z");
        self.separator(&m);
        self.item(&m, "Cut", Some(sel!(cut:)), "x");
        self.item(&m, "Copy", Some(sel!(copy:)), "c");
        self.item(&m, "Paste", Some(sel!(paste:)), "v");
        self.item(&m, "Delete", Some(sel!(delete:)), "");
        self.item(&m, "Select All", Some(sel!(selectAll:)), "a");
        submenu("Edit", &m);

        let m = self.menu("View");
        self.item(&m, "Enter Full Screen", Some(sel!(toggleFullScreen:)), "f")
            .setKeyEquivalentModifierMask(NSEventModifierFlags::Control | NSEventModifierFlags::Command);
        submenu("View", &m);

        // Everything the main window's buttons do, for the keyboard and for when the window is closed.
        let m = self.menu("Audio");
        let enabled = self.call(&m, "Convolution", || act(|s| s.set_enabled(!s.enabled)), "e");
        let bypass = self.call(&m, "Bypass", || act(|s| s.set_bypass(!s.bypass)), "b");
        self.separator(&m);
        self.call(&m, "Reset Preamp", || act(AppState::reset_preamp), "");
        self.call(&m, "Test Speakers", || act(AppState::run_surround_test), "");
        self.call(&m, "Recenter Head Tracking", || act(|s| s.head.recenter()), "");
        submenu("Audio", &m);
        let checks = Checks { enabled, bypass };

        let window = self.menu("Window");
        self.item(&window, "Minimize", Some(sel!(performMiniaturize:)), "m");
        self.item(&window, "Zoom", Some(sel!(performZoom:)), "");
        self.separator(&window);
        submenu("Window", &window);
        let help = self.menu("Help");
        self.item(&help, "BRIR Convolver Help", Some(sel!(showHelp:)), "?");
        submenu("Help", &help);
        self.call(&window, MAIN, open_main, "");
        self.separator(&window);
        self.item(&window, "Bring All to Front", Some(sel!(arrangeInFront:)), "");

        app.setMainMenu(Some(&bar));
        app.setWindowsMenu(Some(&window));
        app.setHelpMenu(Some(&help));
        checks
    }

    fn menu_bar_item(&mut self) -> MenuBarItem {
        let m = self.menu("");
        m.setAutoenablesItems(false);
        let enabled = self.call(&m, "Convolution enabled", || act(|s| s.set_enabled(!s.enabled)), "");
        let bypass = self.call(&m, "Bypass", || act(|s| s.set_bypass(!s.bypass)), "");
        self.separator(&m);
        let status = self.item(&m, "", None, "");
        status.setEnabled(false);
        self.separator(&m);
        fn front(open: fn()) {
            open();
            #[allow(deprecated)]
            NSApplication::sharedApplication(mtm()).activateIgnoringOtherApps(true);
        }
        self.call(&m, "Open BRIR Convolver", || front(open_main), "");
        self.call(&m, "Settings…", || front(|| open_settings(Pane::last())), "");
        self.item(&m, "Quit", Some(sel!(terminate:)), "q");
        // SAFETY: a constant length; the item is kept for the life of the app.
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        item.setMenu(Some(&m));
        MenuBarItem { item, icon: "", checks: Checks { enabled, bypass }, status }
    }
}

impl MenuBarItem {
    fn update(&mut self, s: &AppState) {
        let icon = match (s.running, s.bypass) {
            (false, _) => "headphones",
            (_, true) => "headphones.circle",
            _ => "headphones.circle.fill",
        };
        if icon != self.icon {
            self.icon = icon;
            let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(icon), Some(&ns(MAIN)));
            if let Some(b) = self.item.button(mtm()) {
                b.setImage(image.as_deref())
            }
        }
        self.checks.update(s);
        if self.status.title().to_string() != s.status {
            self.status.setTitle(&ns(&s.status));
        }
    }
}

// MARK: App

define_class!(
    // SAFETY: NSObject has no subclassing requirements.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BRIRAppDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}
    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn launched(&self, _: &NSNotification) {
            NSWindow::setAllowsAutomaticWindowTabbing(false, mtm());
            state::launch();
            open_main();
            #[allow(deprecated)]
            NSApplication::sharedApplication(mtm()).activateIgnoringOtherApps(false);
        }
        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _: &NSNotification) {
            state::quit()
        }
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn terminate_after_last_window(&self, _: &NSApplication) -> bool {
            false
        }
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopen(&self, _: &NSApplication, has_visible_windows: bool) -> bool {
            if !has_visible_windows {
                open_main()
            }
            true
        }
        #[unsafe(method(applicationSupportsSecureRestorableState:))]
        fn secure_state(&self, _: &NSApplication) -> bool {
            true
        }
    }
    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowWillClose:))]
        fn will_close(&self, n: &NSNotification) {
            if let Some(w) = n.object().and_then(|o| o.downcast::<NSWindow>().ok()) {
                window_closed(&w)
            }
        }
        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn scale_changed(&self, _: &NSNotification) {
            changed()
        }
        #[unsafe(method(windowDidChangeOcclusionState:))]
        fn occlusion_changed(&self, _: &NSNotification) {
            changed()
        }
    }
);

/// Run the app; returns when it quits.
pub fn run() {
    let mtm = mtm();
    let app = NSApplication::sharedApplication(mtm);
    state::put_output_back_on_failure();
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    // SAFETY: NSObject's initialiser.
    let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::alloc(mtm), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    let mut menus = MenuBuilder { targets: vec![] };
    let checks = menus.main_menu(&app);
    let menu_bar = menus.menu_bar_item();
    let (main, settings, sheet, choices) = (None, None, None, None);
    UI.set(Some(Ui { delegate, menu_bar, checks, _targets: menus.targets, main, settings, sheet, choices }));
    app.run();
}
