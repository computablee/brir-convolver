//! The app's windows, menus and menu-bar item. Everything shown is brought up to date from the state by `refresh`,
//! which runs at most once per pass of the main run loop, however much has changed.

mod analysis;
mod calibration;
mod form;
mod kit;
mod main_window;
mod plot;

use crate::main_queue::on_main;
use crate::state::{self, act, AppState};
use analysis::{AnalysisWindow, Choices};
use block2::RcBlock;
use calibration::Sheet;
use form::{scroll_view, Form};
use kit::{mtm, ns, rect, Action, Target};
use main_window::Local;
use objc2::rc::Retained;
use objc2::runtime::{ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, MainThreadOnly};
use objc2_app_kit::*;
use objc2_foundation::*;
use objc2_uniform_type_identifiers::{UTTypeAudio, UTTypeFolder, UTTypeWAV};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;

const MAIN: &str = "BRIR Convolver";
const ANALYSIS: &str = "BRIR Analysis";

struct MainWindow {
    window: Retained<NSWindow>,
    form: Form,
    local: Local,
    sheet: Option<Sheet>,
}

struct MenuBarItem {
    item: Retained<NSStatusItem>,
    icon: &'static str,
    enabled: Retained<NSMenuItem>,
    bypass: Retained<NSMenuItem>,
    status: Retained<NSMenuItem>,
}

struct Ui {
    delegate: Retained<Delegate>,
    menu_bar: MenuBarItem,
    /// What the menu items do.
    _targets: Vec<Retained<Target>>,
    main: Option<MainWindow>,
    analysis: Option<AnalysisWindow>,
    /// The analysis window's settings while it is closed.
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
fn with_analysis(f: impl FnOnce(&mut AnalysisWindow)) {
    with_ui(|ui| ui.analysis.iter_mut().for_each(f_once(f)));
}
/// An FnMut that calls `f` the first time.
fn f_once<T>(f: impl FnOnce(&mut T)) -> impl FnMut(&mut T) {
    let mut f = Some(f);
    move |x| {
        if let Some(f) = f.take() {
            f(x)
        }
    }
}
fn hover_changed(over: bool) {
    with_analysis(|w| w.hover_changed(over))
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
            state::with(refresh)
        })
    }
}


fn refresh(s: &AppState) {
    let hidden_too = HIDDEN_TOO.take();
    let visible = |w: &NSWindow| hidden_too || w.occlusionState().contains(NSWindowOcclusionState::Visible);
    with_ui(|ui| {
        ui.menu_bar.update(s);
        if let Some(main) = ui.main.as_mut().filter(|m| visible(&m.window)) {
            main.update(s);
        }
        if let Some(a) = ui.analysis.as_mut().filter(|a| visible(&a.window)) {
            a.update(s);
        }
    });
}

impl MainWindow {
    fn update(&mut self, s: &AppState) {
        self.form.update(&main_window::sections(s, &self.local));
        match &mut self.sheet {
            Some(sheet) if s.head.calibration_visible => sheet.update(&s.head),
            Some(sheet) => {
                self.window.endSheet(&sheet.window);
                self.sheet = None;
            }
            None if s.head.calibration_visible => {
                let sheet = Sheet::new(&s.head);
                self.window.beginSheet_completionHandler(&sheet.window, None);
                self.sheet = Some(sheet);
            }
            None => {}
        }
    }
}

fn form_resized() {
    if !with_ui(|ui| ui.main.iter().for_each(|m| m.form.layout())) {
        changed()
    }
}
fn toggle_positions() {
    with_ui(|ui| ui.main.iter_mut().for_each(|m| m.local.positions_open ^= true));
    changed();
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

pub fn open_main() {
    let mut window = None;
    with_ui(|ui| {
        if ui.main.is_none() {
            let style = NSWindowStyleMask::FullSizeContentView;
            let w = new_window(MAIN, NSSize::new(900.0, 672.0), NSSize::new(560.0, 672.0), "main", style);
            w.setDelegate(Some(ProtocolObject::from_ref(&*ui.delegate)));
            let form = main_window::new_form(form_resized);
            let frame = w.contentView().map_or(NSRect::ZERO, |v| v.bounds());
            w.setContentView(Some(&scroll_view(&form.doc, frame)));
            ui.main = Some(MainWindow { window: w, form, local: Local::new(), sheet: None });
        }
        window = ui.main.as_ref().map(|m| m.window.clone());
    });
    act(AppState::refresh_launch_at_login);
    state::with(|s| with_ui(|ui| ui.main.iter_mut().for_each(|m| m.update(s))));
    if let Some(w) = window {
        w.makeKeyAndOrderFront(None);
    }
}

pub fn open_analysis() {
    let mut window = None;
    with_ui(|ui| {
        if ui.analysis.is_none() {
            let size = NSSize::new(1180.0, 748.0);
            let w = new_window(ANALYSIS, size, NSSize::new(940.0, 640.0), "viz", NSWindowStyleMask::empty());
            w.setIdentifier(Some(&ns("viz")));
            // SAFETY: the class conforms to NSWindowRestoration.
            unsafe { w.setRestorationClass(Some(<Delegate as objc2::ClassType>::class())) };
            w.setDelegate(Some(ProtocolObject::from_ref(&*ui.delegate)));
            let choices = ui.choices.take().unwrap_or_else(Choices::new);
            ui.analysis = Some(AnalysisWindow::new(w, choices));
        }
        window = ui.analysis.as_ref().map(|a| a.window.clone());
    });
    act(|s| s.want_analysis(true));
    state::with(|s| with_ui(|ui| ui.analysis.iter_mut().for_each(|a| a.update(s))));
    if let Some(w) = window {
        w.makeKeyAndOrderFront(None);
    }
}

/// Windows are taken apart when they close, and made anew when they open.
fn window_closed(w: &NSWindow) {
    let is = |other: &NSWindow| std::ptr::eq(w, other);
    with_ui(|ui| {
        if let Some(a) = ui.analysis.take_if(|a| is(&a.window)) {
            ui.choices = Some(a.take_choices());
            on_main(|| act(|s| s.want_analysis(false)));
            later_drop(a);
        }
        if let Some(m) = ui.main.take_if(|m| is(&m.window)) {
            on_main(|| act(|s| s.head.cancel_calibration()));
            later_drop(m);
        }
    });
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
    let mut window = None;
    with_ui(|ui| window = ui.main.as_ref().map(|m| m.window.clone()));
    let Some(window) = window else { return };
    let panel = NSOpenPanel::openPanel(mtm());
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

    fn main_menu(&mut self, app: &NSApplication) {
        let bar = self.menu("");
        let submenu = |title: &str, m: &NSMenu| {
            let i = self.item(&bar, title, None, "");
            i.setSubmenu(Some(m));
        };
        let option = NSEventModifierFlags::Option | NSEventModifierFlags::Command;

        let m = self.menu(MAIN);
        self.item(&m, "About BRIR Convolver", Some(sel!(orderFrontStandardAboutPanel:)), "");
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

        let window = self.menu("Window");
        self.item(&window, "Close", Some(sel!(performClose:)), "w");
        self.item(&window, "Minimize", Some(sel!(performMiniaturize:)), "m");
        self.item(&window, "Zoom", Some(sel!(performZoom:)), "");
        self.separator(&window);
        submenu("Window", &window);
        let help = self.menu("Help");
        self.item(&help, "BRIR Convolver Help", Some(sel!(showHelp:)), "?");
        submenu("Help", &help);
        self.call(&window, MAIN, open_main, "");
        self.call(&window, ANALYSIS, open_analysis, "");
        self.separator(&window);
        self.item(&window, "Bring All to Front", Some(sel!(arrangeInFront:)), "");

        app.setMainMenu(Some(&bar));
        app.setWindowsMenu(Some(&window));
        app.setHelpMenu(Some(&help));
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
        self.call(&m, "Open BRIR Convolver…", || front(open_main), "");
        self.call(&m, "BRIR Analysis…", || front(open_analysis), "");
        self.item(&m, "Quit", Some(sel!(terminate:)), "q");
        // SAFETY: a constant length; the item is kept for the life of the app.
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        item.setMenu(Some(&m));
        MenuBarItem { item, icon: "", enabled, bypass, status }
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
        self.enabled.setState(s.enabled as isize);
        self.bypass.setState(s.bypass as isize);
        self.bypass.setEnabled(s.enabled);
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
    /// The analysis window comes back after a restart if it was open. (The main window always opens.)
    unsafe impl NSWindowRestoration for Delegate {
        #[unsafe(method(restoreWindowWithIdentifier:state:completionHandler:))]
        fn restore(
            id: &NSString,
            _: &NSCoder,
            done: &block2::DynBlock<dyn Fn(*mut NSWindow, *mut NSError)>,
        ) {
            if id.to_string() == "viz" {
                on_main(open_analysis); // once launching has finished
            }
            done.call((std::ptr::null_mut(), std::ptr::null_mut()));
        }
    }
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
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    // SAFETY: NSObject's initialiser.
    let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::alloc(mtm), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    let mut menus = MenuBuilder { targets: vec![] };
    menus.main_menu(&app);
    let menu_bar = menus.menu_bar_item();
    UI.set(Some(Ui { delegate, menu_bar, _targets: menus.targets, main: None, analysis: None, choices: None }));
    app.run();
}
