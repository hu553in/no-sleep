mod alarm;
mod audio;
mod mcp;
mod wake;

use std::cell::{Cell, OnceCell, RefCell};
use std::num::NonZeroU16;
use std::time::Duration;

use alarm::{Alarm, UpdateAlarm};
use jiff::civil::date;
use jiff::tz::Offset;
use jiff::{Timestamp, ZonedDateTime};
use objc2::rc::Retained;
use objc2::runtime::{ProtocolObject, Sel};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;
use uuid::Uuid;
use wake::{Phase, WakeTiming, continuous_now, protection_enabled};

struct AlarmWindow {
    window: Retained<NSWindow>,
    clock: Retained<NSTextField>,
}

struct Editor {
    original: Option<Alarm>,
    window: Retained<NSWindow>,
    time: Retained<NSDatePicker>,
    daily: Retained<NSButton>,
    enabled: Retained<NSButton>,
}

struct PortDialog {
    window: Retained<NSWindow>,
    port: Retained<NSTextField>,
    message: Retained<NSTextField>,
}

struct App {
    prefs: Retained<NSUserDefaults>,
    alarms: RefCell<Vec<Alarm>>,
    phase: Cell<Phase>,
    confirming_quit: Cell<bool>,
    mcp: RefCell<Option<tokio::runtime::Runtime>>,
    port_dialog: OnceCell<PortDialog>,
    volume_tick: Cell<u64>,
    activity: RefCell<Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>>,
    sound: Retained<NSSound>,
    ping: Option<Retained<NSSound>>,
    status: OnceCell<Retained<NSStatusItem>>,
    menu: Retained<NSMenu>,
    alert: RefCell<Option<AlarmWindow>>,
    editor: RefCell<Option<Editor>>,
}

define_class!(
    #[unsafe(super(NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    struct AlarmPanel;

    impl AlarmPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool { true }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = App]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish(&self, _: &NSNotification) {
            let state = self.ivars();
            let status = state.status.get_or_init(|| NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength));
            status.setMenu(Some(&state.menu));
            if let Some(button) = status.button(self.mtm())
                && let Some(icon) = NSApplication::sharedApplication(self.mtm()).applicationIconImage()
            {
                let icon = icon.copy();
                icon.setSize(NSSize::new(18., 18.));
                icon.setAccessibilityDescription(Some(ns_string!("NoSleep")));
                button.setImage(Some(&icon));
                button.setImagePosition(NSCellImagePosition::ImageLeading);
            }
            if !state.prefs.boolForKey(ns_string!("mcpDisabled")) {
                self.start_mcp(self.mcp_port());
            }
            self.refresh();
            let now = continuous_now();
            if let Some(phase) = Phase::load(&state.prefs, now) {
                self.enter(phase, now);
            }
            // Keep deadlines running while the menu or quit confirmation is open.
            unsafe {
                let timer = NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(1.0, self, sel!(tick:), None, true);
                NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
                NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                    self, sel!(systemTimeZoneDidChange:), Some(NSSystemTimeZoneDidChangeNotification), None,
                );
            }
            self.update(false);
        }

        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _: &NSApplication) -> NSApplicationTerminateReply {
            let state = self.ivars();
            if state.phase.get().protected() {
                if let Some(alert) = state.alert.borrow().as_ref() {
                    show(&alert.window);
                }
                return NSApplicationTerminateReply::TerminateCancel;
            }
            if !protection_enabled(&state.prefs) {
                return NSApplicationTerminateReply::TerminateNow;
            }
            if state.confirming_quit.get() {
                return NSApplicationTerminateReply::TerminateCancel;
            }
            let next = alarm::next_alarm(&state.alarms.borrow(), &ZonedDateTime::now()).map(Alarm::time);
            let Some(time) = next else { return NSApplicationTerminateReply::TerminateNow };

            let prompt = NSAlert::new(self.mtm());
            prompt.setMessageText(ns_string!("Quit NoSleep?"));
            prompt.setInformativeText(&NSString::from_str(&format!("Your {time} alarm won’t ring.")));
            let cancel = prompt.addButtonWithTitle(ns_string!("Cancel"));
            prompt.addButtonWithTitle(ns_string!("Quit"));
            // AppKit otherwise assigns Escape to Cancel and leaves the dialog without a default.
            cancel.setKeyEquivalent(ns_string!("\r"));
            state.confirming_quit.set(true);
            show(&prompt.window());
            let reply = prompt.runModal();
            state.confirming_quit.set(false);
            if reply == NSAlertSecondButtonReturn {
                self.update(false);
                if !state.phase.get().protected() {
                    return NSApplicationTerminateReply::TerminateNow;
                }
            }
            NSApplicationTerminateReply::TerminateCancel
        }
    }

    impl Delegate {
        #[unsafe(method(tick:))]
        fn tick(&self, _: &NSTimer) { self.update(false); }

        #[unsafe(method(systemTimeZoneDidChange:))]
        fn system_time_zone_did_change(&self, _: &NSNotification) {
            jiff::tz::reset_system_time_zone_cache();
        }

        #[unsafe(method(openHelp:))]
        fn open_help(&self, _: &NSMenuItem) {
            let url = NSURL::URLWithString(ns_string!("https://github.com/hu553in/no-sleep/blob/main/README.md")).unwrap();
            NSWorkspace::sharedWorkspace().openURL(&url);
        }

        #[unsafe(method(stopAlarm:))]
        fn stop_alarm(&self, _: &NSButton) {
            let now = continuous_now();
            let state = self.ivars();
            let phase = state.phase.get().stop(now, WakeTiming::load(&state.prefs));
            self.enter(phase, now);
        }

        #[unsafe(method(confirmAwake:))]
        fn confirm_awake(&self, _: &NSButton) {
            let now = continuous_now();
            let phase = self.ivars().phase.get().confirm(now);
            self.enter(phase, now);
        }

        #[unsafe(method(testAlarm:))]
        fn test_alarm(&self, _: &NSMenuItem) {
            let state = self.ivars();
            if state.phase.get() == Phase::Idle {
                self.enter(Phase::Idle.ring(protection_enabled(&state.prefs)), continuous_now());
            }
        }

        #[unsafe(method(toggleMcp:))]
        fn toggle_mcp(&self, _: &NSMenuItem) {
            let state = self.ivars();
            if state.mcp.take().is_some() {
                state.prefs.setBool_forKey(true, ns_string!("mcpDisabled"));
                self.refresh_menu();
            } else if let Some(dialog) = state.port_dialog.get()
                && dialog.window.isVisible()
            {
                self.show_form(&dialog.window);
            } else {
                self.start_mcp(self.mcp_port());
            }
        }

        #[unsafe(method(useMcpPort:))]
        fn use_mcp_port(&self, _: &NSButton) {
            let Some(dialog) = self.ivars().port_dialog.get() else { return };
            match dialog.port.stringValue().to_string().trim().parse::<NonZeroU16>() {
                Ok(port) => self.start_mcp(port),
                Err(_) => {
                    dialog.message.setStringValue(ns_string!("Enter a port number from 1 to 65535."));
                    unsafe { dialog.port.selectText(None); }
                }
            }
        }

        #[unsafe(method(toggleProtection:))]
        fn toggle_protection(&self, _: &NSMenuItem) {
            let state = self.ivars();
            if state.phase.get() == Phase::Idle {
                state.prefs.setBool_forKey(protection_enabled(&state.prefs), ns_string!("alarmProtectionDisabled"));
                self.refresh_menu();
            }
        }

        #[unsafe(method(setCheckDelay:))]
        fn set_check_delay(&self, item: &NSMenuItem) {
            self.change_timing(|timing| timing.delay_secs = item.tag() as u32);
        }

        #[unsafe(method(setCheckTimeout:))]
        fn set_check_timeout(&self, item: &NSMenuItem) {
            self.change_timing(|timing| {
                if timing.delay_secs != 0 {
                    timing.timeout_secs = item.tag() as u32;
                }
            });
        }

        #[unsafe(method(toggleAlarm:))]
        fn toggle_alarm(&self, item: &NSMenuItem) {
            if let Some(id) = menu_alarm_id(item) {
                let _ = self.change_alarm(id, |a| {
                    a.enabled = !a.enabled;
                    Ok(())
                });
            }
        }

        #[unsafe(method(deleteAlarm:))]
        fn delete_alarm(&self, item: &NSMenuItem) {
            if let Some(id) = menu_alarm_id(item) {
                let _ = self.remove_alarm(id);
            }
        }

        #[unsafe(method(addAlarm:))]
        fn add_alarm(&self, _: &NSMenuItem) {
            self.open_editor(None);
        }

        #[unsafe(method(editAlarm:))]
        fn edit_alarm(&self, item: &NSMenuItem) {
            let Some(id) = menu_alarm_id(item) else { return };
            let alarm = self.ivars().alarms.borrow().iter().find(|a| a.id == id).cloned();
            if let Some(alarm) = alarm {
                self.open_editor(Some(alarm));
            }
        }

        #[unsafe(method(saveAlarm:))]
        fn save_alarm(&self, _: &NSButton) {
            let Some(editor) = self.ivars().editor.take() else { return };
            let seconds = editor.time.dateValue().timeIntervalSince1970() as i64;
            let time = Offset::UTC.to_datetime(Timestamp::from_second(seconds).unwrap());
            let (hour, minute) = (time.hour() as u32, time.minute() as u32);
            let repeats = editor.daily.state() != 0;
            let enabled = editor.enabled.state() != 0;
            if let Some(original) = editor.original {
                let update = UpdateAlarm::from_editor(&original, hour, minute, repeats, enabled);
                if !update.is_empty() {
                    let _ = self.change_alarm(update.id, |a| update.apply(a));
                }
            } else {
                self.insert_alarm(Alarm::new(hour, minute, repeats, enabled));
            }
            editor.window.close();
        }
    }
);

fn alert_text(phase: Phase, wall: &ZonedDateTime, now: Duration) -> String {
    match phase {
        Phase::Ringing(_) | Phase::UnprotectedRinging => wall.strftime("%H:%M:%S").to_string(),
        Phase::Checking(check) => format!("Alarm rings again in {}s", check.remaining_seconds(now)),
        Phase::Idle | Phase::Waiting(_) => String::new(),
    }
}

fn menu_alarm_id(item: &NSMenuItem) -> Option<Uuid> {
    let id = item.representedObject()?.downcast::<NSString>().ok()?;
    Uuid::parse_str(&id.to_string()).ok()
}

fn show(window: &NSWindow) {
    // activate() requires macOS 14; the bundle also supports Ventura.
    #[allow(deprecated)]
    NSApplication::sharedApplication(window.mtm()).activateIgnoringOtherApps(true);
    window.makeKeyAndOrderFront(None);
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

impl Delegate {
    fn new(
        mtm: MainThreadMarker,
        prefs: Retained<NSUserDefaults>,
    ) -> Result<Retained<Self>, String> {
        let (alarms, assigned_ids) = match prefs.objectForKey(ns_string!("alarms")) {
            Some(data) => data
                .downcast::<NSData>()
                .map_err(|_| "Unexpected alarm data format".to_owned())
                .and_then(|data| alarm::decode_schedule(&data.to_vec()))
                .map_err(|error| {
                    format!(
                        "Restore your saved alarms from a backup, then reopen NoSleep.\n\n{error}"
                    )
                })?,
            None => (Vec::new(), false),
        };
        let sound = NSSound::initWithData(
            NSSound::alloc(),
            &NSData::with_bytes(include_bytes!("../assets/sounds/520_hz_t_3.wav")),
        )
        .ok_or("Reinstall NoSleep to restore the 520 Hz alarm sound.")?;
        sound.setLoops(true);
        sound.setVolume(1.0);
        let this = Self::alloc(mtm).set_ivars(App {
            prefs,
            alarms: alarms.into(),
            phase: Cell::new(Phase::Idle),
            confirming_quit: Cell::new(false),
            mcp: RefCell::default(),
            port_dialog: OnceCell::new(),
            volume_tick: Cell::new(0),
            activity: RefCell::default(),
            sound,
            ping: NSSound::soundNamed(ns_string!("Ping")),
            status: OnceCell::new(),
            menu: NSMenu::new(mtm),
            alert: RefCell::default(),
            editor: RefCell::default(),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        if assigned_ids {
            this.save_alarms();
        }
        Ok(this)
    }

    fn insert_alarm(&self, alarm: Alarm) -> Alarm {
        let alarms = &self.ivars().alarms;
        let index = alarms.borrow().len();
        alarms.borrow_mut().push(alarm);
        self.update(true);
        alarms.borrow()[index].clone()
    }

    fn change_alarm(
        &self,
        id: Uuid,
        edit: impl FnOnce(&mut Alarm) -> Result<(), String>,
    ) -> Result<Alarm, String> {
        let alarms = &self.ivars().alarms;
        let index = alarms
            .borrow()
            .iter()
            .position(|a| a.id == id)
            .ok_or("Alarm not found")?;
        edit(&mut alarms.borrow_mut()[index])?;
        self.update(true);
        Ok(alarms.borrow()[index].clone())
    }

    fn remove_alarm(&self, id: Uuid) -> Result<Alarm, String> {
        let mut alarms = self.ivars().alarms.borrow_mut();
        let index = alarms
            .iter()
            .position(|a| a.id == id)
            .ok_or("Alarm not found")?;
        let removed = alarms.remove(index);
        drop(alarms);
        if let Some(editor) = self
            .ivars()
            .editor
            .borrow_mut()
            .take_if(|editor| editor.original.as_ref().is_some_and(|a| a.id == id))
        {
            editor.window.close();
        }
        self.update(true);
        Ok(removed)
    }

    fn save_alarms(&self) {
        let state = self.ivars();
        let data = NSData::with_bytes(&serde_json::to_vec(&*state.alarms.borrow()).unwrap());
        unsafe {
            state
                .prefs
                .setObject_forKey(Some(&data), ns_string!("alarms"));
        }
    }

    fn update(&self, schedule_changed: bool) {
        let state = self.ivars();
        let wall = ZonedDateTime::now();
        let now = continuous_now();
        let mut next = state.phase.get().advance(now);
        let due = alarm::take_due(&mut state.alarms.borrow_mut(), wall.datetime());
        if due {
            next = next.ring(protection_enabled(&state.prefs));
        }
        let changed = schedule_changed || due;
        if changed {
            self.save_alarms();
        }
        self.refresh_title(&wall);
        if state.phase.get() != next {
            self.enter(next, now);
            return;
        }
        if changed {
            self.refresh();
        }

        if next.protected() && state.volume_tick.get() != now.as_secs() / 2 {
            self.enforce_volume(now);
        }
        if let Some(alert) = state.alert.borrow().as_ref() {
            if next.is_ringing() && !state.sound.isPlaying() {
                state.sound.play();
            }
            alert
                .clock
                .setStringValue(&NSString::from_str(&alert_text(next, &wall, now)));
        }
    }

    fn enforce_volume(&self, now: Duration) {
        audio::maximize_output();
        self.ivars().volume_tick.set(now.as_secs() / 2);
    }

    fn enter(&self, next: Phase, now: Duration) {
        let state = self.ivars();
        let previous = state.phase.replace(next);
        if previous == next {
            return;
        }

        next.persist_after(previous, &state.prefs, now);
        if previous.is_ringing() {
            state.sound.stop();
        }
        if let Some(ping) = &state.ping {
            ping.stop();
        }
        if let Some(alert) = state.alert.take() {
            if let Some(children) = alert.window.childWindows() {
                for i in 0..children.count() {
                    let child = children.objectAtIndex(i);
                    alert.window.removeChildWindow(&child);
                    child.setLevel(NSNormalWindowLevel);
                }
            }
            alert.window.close();
        }
        if next.protected() {
            if state.confirming_quit.get() {
                NSApplication::sharedApplication(self.mtm())
                    .stopModalWithCode(NSModalResponseCancel);
            }
            self.enforce_volume(now);
        }
        match next {
            Phase::Ringing(_) | Phase::UnprotectedRinging => {
                state.sound.play();
                self.open_alert(next, now);
            }
            Phase::Checking(_) => {
                self.open_alert(next, now);
                if let Some(ping) = &state.ping {
                    ping.setVolume(0.7);
                    ping.play();
                }
            }
            Phase::Idle | Phase::Waiting(_) => {}
        }
        self.refresh();
    }

    fn refresh(&self) {
        let state = self.ivars();
        let armed =
            state.phase.get() != Phase::Idle || state.alarms.borrow().iter().any(|a| a.enabled);
        let mut activity = state.activity.borrow_mut();
        if armed {
            activity.get_or_insert_with(|| {
                NSProcessInfo::processInfo().beginActivityWithOptions_reason(
                    NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
                    ns_string!("An alarm is scheduled or active"),
                )
            });
        } else if let Some(token) = activity.take() {
            unsafe {
                NSProcessInfo::processInfo().endActivity(&token);
            }
        }
        drop(activity);
        self.refresh_menu();
    }

    fn show_form(&self, window: &NSWindow) {
        if let Some(alert) = self.ivars().alert.borrow().as_ref() {
            if window.parentWindow().is_none() {
                unsafe {
                    alert
                        .window
                        .addChildWindow_ordered(window, NSWindowOrderingMode::Above);
                }
            }
        } else {
            window.setLevel(NSNormalWindowLevel);
        }
        show(window);
    }

    fn item(
        &self,
        menu: &NSMenu,
        title: &str,
        action: Option<Sel>,
        alarm: Option<&Alarm>,
    ) -> Retained<NSMenuItem> {
        unsafe {
            let item = menu.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str(title),
                action,
                ns_string!(""),
            );
            item.setTarget(Some(self));
            if let Some(alarm) = alarm {
                let id = NSString::from_str(&alarm.id.to_string());
                item.setRepresentedObject(Some(&id));
                item.setToolTip(Some(&id));
                item.setState(isize::from(alarm.enabled));
            }
            item
        }
    }

    fn mcp_port(&self) -> NonZeroU16 {
        u16::try_from(self.ivars().prefs.integerForKey(ns_string!("mcpPort")))
            .ok()
            .and_then(NonZeroU16::new)
            .unwrap_or(mcp::DEFAULT_PORT)
    }

    fn start_mcp(&self, port: NonZeroU16) {
        let state = self.ivars();
        match mcp::start(port) {
            Ok(server) => {
                *state.mcp.borrow_mut() = Some(server);
                state
                    .prefs
                    .setInteger_forKey(port.get() as isize, ns_string!("mcpPort"));
                state.prefs.setBool_forKey(false, ns_string!("mcpDisabled"));
                if let Some(dialog) = state.port_dialog.get() {
                    dialog.window.close();
                }
                self.refresh_menu();
            }
            Err(error) => {
                let message = if error.kind() == std::io::ErrorKind::AddrInUse {
                    format!("Port {port} is already in use. Choose another port.")
                } else {
                    format!("Could not start MCP on port {port}: {error}")
                };
                let dialog = state.port_dialog.get_or_init(|| self.make_port_dialog());
                dialog.message.setStringValue(&NSString::from_str(&message));
                dialog
                    .port
                    .setStringValue(&NSString::from_str(&port.to_string()));
                self.show_form(&dialog.window);
                unsafe {
                    dialog.port.selectText(None);
                }
            }
        }
    }

    fn make_port_dialog(&self) -> PortDialog {
        let mtm = self.mtm();
        let window = self.form_window(ns_string!("MCP Server Port"), 150.);
        let view = window.contentView().unwrap();
        let message = NSTextField::wrappingLabelWithString(ns_string!(""), mtm);
        message.setFrame(rect(22., 92., 296., 40.));
        view.addSubview(&message);

        let port = NSTextField::initWithFrame(NSTextField::alloc(mtm), rect(22., 64., 296., 24.));
        port.setPlaceholderString(Some(ns_string!("Port number")));
        view.addSubview(&port);
        window.setInitialFirstResponder(Some(&port));

        let cancel = self.button(
            "Cancel",
            sel!(performClose:),
            rect(116., 16., 92., 32.),
            &view,
        );
        unsafe {
            cancel.setTarget(Some(&window));
        }
        cancel.setKeyEquivalent(ns_string!("\u{1b}"));
        let start = self.button(
            "Start Server",
            sel!(useMcpPort:),
            rect(208., 16., 112., 32.),
            &view,
        );
        start.setKeyEquivalent(ns_string!("\r"));
        PortDialog {
            window,
            port,
            message,
        }
    }

    fn change_timing(&self, change: impl FnOnce(&mut WakeTiming)) {
        let state = self.ivars();
        if state.phase.get() == Phase::Idle && protection_enabled(&state.prefs) {
            let mut timing = WakeTiming::load(&state.prefs);
            change(&mut timing);
            timing.save(&state.prefs);
            self.refresh_menu();
        }
    }

    fn settings_menu(&self) -> Retained<NSMenu> {
        let state = self.ivars();
        let settings = NSMenu::new(self.mtm());
        settings.setAutoenablesItems(false);

        let address = format!(":{}{}", self.mcp_port(), mcp::PATH);
        let title = format!("MCP Server  {address}");
        let mcp_item = self.item(&settings, &title, Some(sel!(toggleMcp:)), None);
        let title = mcp_item.title();
        let styled = NSMutableAttributedString::from_nsstring(&title);
        unsafe {
            styled.addAttribute_value_range(
                NSForegroundColorAttributeName,
                &NSColor::secondaryLabelColor(),
                title.rangeOfString(&NSString::from_str(&address)),
            );
        }
        mcp_item.setAttributedTitle(Some(&styled));
        mcp_item.setState(isize::from(state.mcp.borrow().is_some()));
        mcp_item.setToolTip(Some(&NSString::from_str(&format!(
            "http://127.0.0.1{address}"
        ))));

        let protection = protection_enabled(&state.prefs);
        let idle = state.phase.get() == Phase::Idle;
        let item = self.item(
            &settings,
            "Alarm Protection",
            Some(sel!(toggleProtection:)),
            None,
        );
        item.setState(isize::from(protection));
        item.setEnabled(idle);

        let timing = WakeTiming::load(&state.prefs);
        let editable = idle && protection;
        for (title, options, selected, action, enabled) in [
            (
                "Wake-Up Check Delay",
                WakeTiming::DELAYS,
                timing.delay_secs,
                sel!(setCheckDelay:),
                editable,
            ),
            (
                "Wake-Up Check Timeout",
                WakeTiming::TIMEOUTS,
                timing.timeout_secs,
                sel!(setCheckTimeout:),
                editable && timing.delay_secs != 0,
            ),
        ] {
            let choices = NSMenu::new(self.mtm());
            for &seconds in options {
                let label = match seconds {
                    0 => "Off".into(),
                    s if s % 60 == 0 => format!("{} min", s / 60),
                    s => format!("{s} sec"),
                };
                let item = self.item(&choices, &label, Some(action), None);
                item.setTag(seconds as isize);
                item.setState(isize::from(seconds == selected));
            }
            let item = self.item(&settings, title, None, None);
            item.setSubmenu(Some(&choices));
            item.setEnabled(enabled);
        }
        settings
    }

    fn refresh_title(&self, now: &ZonedDateTime) {
        let state = self.ivars();
        let mtm = self.mtm();
        let alarms = state.alarms.borrow();
        let next = alarm::next_alarm(&alarms, now);
        let title = next.map(Alarm::time).unwrap_or_default();
        if let Some(button) = state.status.get().and_then(|item| item.button(mtm)) {
            let title = NSString::from_str(&title);
            if button.title() != title {
                button.setTitle(&title);
            }
        }
    }

    fn refresh_menu(&self) {
        let state = self.ivars();
        let menu = &state.menu;
        let mtm = self.mtm();
        menu.removeAllItems();
        menu.setAutoenablesItems(false);
        let alarms = state.alarms.borrow();
        let mut sorted: Vec<_> = alarms.iter().collect();
        sorted.sort_by_key(|a| (a.hour, a.minute));
        if sorted.is_empty() {
            self.item(menu, "No alarms", None, None).setEnabled(false);
        }
        let edit = NSMenu::new(mtm);
        let delete = NSMenu::new(mtm);
        for alarm in sorted {
            let frequency = if alarm.repeats { "daily" } else { "once" };
            let title = format!("{} · {frequency}", alarm.time());
            self.item(menu, &title, Some(sel!(toggleAlarm:)), Some(alarm));
            self.item(&edit, &title, Some(sel!(editAlarm:)), Some(alarm));
            self.item(&delete, &title, Some(sel!(deleteAlarm:)), Some(alarm));
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        self.item(menu, "Add Alarm…", Some(sel!(addAlarm:)), None);
        if !alarms.is_empty() {
            self.item(menu, "Edit Alarm…", None, None)
                .setSubmenu(Some(&edit));
            self.item(menu, "Delete Alarm", None, None)
                .setSubmenu(Some(&delete));
        }
        self.item(menu, "Test Alarm Now", Some(sel!(testAlarm:)), None)
            .setEnabled(state.phase.get() == Phase::Idle);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        self.item(menu, "Settings", None, None)
            .setSubmenu(Some(&self.settings_menu()));
        self.item(menu, "Help", Some(sel!(openHelp:)), None);
        let quit = unsafe {
            menu.addItemWithTitle_action_keyEquivalent(
                ns_string!("Quit"),
                Some(sel!(terminate:)),
                ns_string!("q"),
            )
        };
        quit.setEnabled(!state.phase.get().protected());
    }

    fn button(&self, title: &str, action: Sel, frame: NSRect, view: &NSView) -> Retained<NSButton> {
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(title),
                Some(self),
                Some(action),
                self.mtm(),
            )
        };
        button.setFrame(frame);
        view.addSubview(&button);
        button
    }

    fn label(&self, text: &str, size: f64, frame: NSRect, view: &NSView) -> Retained<NSTextField> {
        let label = NSTextField::labelWithString(&NSString::from_str(text), self.mtm());
        label.setFrame(frame);
        label.setAlignment(NSTextAlignment::Center);
        label.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(
            size, 0.0,
        )));
        view.addSubview(&label);
        label
    }

    fn open_alert(&self, phase: Phase, now: Duration) {
        let mtm = self.mtm();
        let ringing = phase.is_ringing();
        let text = alert_text(phase, &ZonedDateTime::now(), now);
        let frame = if ringing {
            NSScreen::mainScreen(mtm).map_or(rect(0., 0., 640., 400.), |s| s.frame())
        } else {
            rect(0., 0., 420., 180.)
        };
        let window: Retained<AlarmPanel> = unsafe {
            msg_send![AlarmPanel::alloc(mtm), initWithContentRect: frame, styleMask: NSWindowStyleMask::Borderless, backing: NSBackingStoreType::Buffered, defer: false]
        };
        unsafe {
            window.setReleasedWhenClosed(false);
        }
        if phase.protected() {
            window.setCanHide(false);
            window.setLevel(NSModalPanelWindowLevel);
            window.setCollectionBehavior(
                NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::FullScreenAuxiliary,
            );
        }
        let view = window.contentView().unwrap();
        let w = frame.size.width;
        let h = frame.size.height;
        let clock = if ringing {
            window.setBackgroundColor(Some(&NSColor::blackColor()));
            let label = self.label(&text, 92., rect(0., h / 2., w, 120.), &view);
            label.setTextColor(Some(&NSColor::whiteColor()));
            self.button(
                "Stop",
                sel!(stopAlarm:),
                rect(w / 2. - 80., h / 2. - 60., 160., 40.),
                &view,
            );
            label
        } else {
            window.center();
            self.label("Are you awake?", 24., rect(0., 118., w, 38.), &view);
            self.button(
                "I'm awake",
                sel!(confirmAwake:),
                rect(w / 2. - 82., 22., 164., 36.),
                &view,
            );
            self.label(&text, 16., rect(0., 78., w, 25.), &view)
        };
        window.setTitle(if ringing {
            ns_string!("Alarm")
        } else {
            ns_string!("Wake-Up Check")
        });
        show(&window);
        self.ivars().alert.replace(Some(AlarmWindow {
            window: Retained::into_super(window),
            clock,
        }));
    }

    fn open_editor(&self, alarm: Option<Alarm>) {
        let editors = &self.ivars().editor;
        if let Some(editor) = editors.borrow().as_ref()
            && editor.window.isVisible()
            && editor.original.as_ref().map(|a| a.id) == alarm.as_ref().map(|a| a.id)
        {
            self.show_form(&editor.window);
            return;
        }
        let editor = self.make_editor(alarm);
        let window = editor.window.clone();
        if let Some(previous) = editors.replace(Some(editor)) {
            previous.window.close();
        }
        self.show_form(&window);
    }

    fn form_window(&self, title: &NSString, height: f64) -> Retained<NSWindow> {
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(self.mtm()),
                rect(0., 0., 340., height),
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe {
            window.setReleasedWhenClosed(false);
        }
        window.setTitle(title);
        window.center();
        window
    }

    fn make_editor(&self, original: Option<Alarm>) -> Editor {
        let mtm = self.mtm();
        let height = if original.is_some() { 226. } else { 174. };
        let window = self.form_window(
            if original.is_some() {
                ns_string!("Edit Alarm")
            } else {
                ns_string!("Add Alarm")
            },
            height,
        );
        let view = window.contentView().unwrap();
        let label = NSTextField::labelWithString(ns_string!("Time"), mtm);
        label.setFrame(rect(24., height - 46., 70., 22.));
        view.addSubview(&label);
        let time = NSDatePicker::initWithFrame(
            NSDatePicker::alloc(mtm),
            rect(104., height - 50., 155., 28.),
        );
        time.setDatePickerStyle(NSDatePickerStyle::TextFieldAndStepper);
        time.setDatePickerElements(NSDatePickerElementFlags::HourMinute);
        // The schedule is a wall-clock time. A fixed picker zone makes every HH:mm representable.
        time.setTimeZone(Some(&NSTimeZone::timeZoneForSecondsFromGMT(0)));
        let (hour, minute) = original.as_ref().map_or((7, 30), |a| (a.hour, a.minute));
        let anchor = date(1970, 1, 1).at(hour as i8, minute as i8, 0, 0);
        let seconds = Offset::UTC.to_timestamp(anchor).unwrap().as_second();
        time.setDateValue(&NSDate::dateWithTimeIntervalSince1970(seconds as f64));
        view.addSubview(&time);
        let checkbox = |title: &NSString, y, checked| {
            let button =
                unsafe { NSButton::checkboxWithTitle_target_action(title, None, None, mtm) };
            button.setFrame(rect(101., y, 170., 24.));
            button.setState(isize::from(checked));
            view.addSubview(&button);
            button
        };
        let daily = checkbox(
            ns_string!("Repeat every day"),
            height - 83.,
            original.as_ref().is_none_or(|a| a.repeats),
        );
        let enabled = checkbox(
            ns_string!("Enabled"),
            height - 110.,
            original.as_ref().is_none_or(|a| a.enabled),
        );
        if let Some(alarm) = &original {
            let last_fired = alarm
                .last_fired
                .map_or_else(|| "Never".into(), |d| d.to_string());
            let details =
                NSString::from_str(&format!("Last fired: {last_fired}\nID: {}", alarm.id));
            let label = NSTextField::wrappingLabelWithString(&details, mtm);
            label.setFont(Some(&NSFont::systemFontOfSize(11.)));
            label.setTextColor(Some(&NSColor::secondaryLabelColor()));
            label.setSelectable(true);
            label.setFrame(rect(24., 62., 292., 34.));
            view.addSubview(&label);
        }
        let action = if original.is_some() { "Save" } else { "Add" };
        let save = self.button(action, sel!(saveAlarm:), rect(198., 16., 118., 32.), &view);
        save.setKeyEquivalent(ns_string!("\r"));
        Editor {
            original,
            window,
            time,
            daily,
            enabled,
        }
    }
}

pub fn run(prefs: Retained<NSUserDefaults>) -> Result<(), String> {
    let mtm = MainThreadMarker::new().expect("AppKit runs on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let delegate = Delegate::new(mtm, prefs).inspect_err(|message| {
        app.finishLaunching();
        let alert = NSAlert::new(mtm);
        alert.setMessageText(ns_string!("NoSleep couldn't start"));
        alert.setInformativeText(&NSString::from_str(message));
        alert.addButtonWithTitle(ns_string!("Quit"));
        show(&alert.window());
        alert.runModal();
    })?;
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.run();
    Ok(())
}
