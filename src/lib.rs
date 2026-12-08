mod alarm;
mod audio;
mod mcp;
mod wake;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashSet;
use std::num::NonZeroU16;
use std::time::Duration;

use alarm::{Alarm, PreRingLock, UpdateAlarm};
use jiff::civil::date;
use jiff::tz::Offset;
use jiff::{Timestamp, ZonedDateTime};
use objc2::rc::Retained;
use objc2::runtime::{ProtocolObject, Sel};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;
use objc2_service_management::{SMAppService, SMAppServiceStatus};
use uuid::Uuid;
use wake::{Phase, WakeTiming, continuous_now, protection_enabled};

const LAUNCH_AT_LOGIN_TITLE: &str = "Launch at Login";

struct AlarmWindow {
    window: Retained<NSWindow>,
    clock: Retained<NSTextField>,
}

struct EditedAlarm {
    saved: Alarm,
    draft_time: Option<(u32, u32)>,
    draft_enabled: Option<bool>,
    draft_repeats: Option<bool>,
    details: Retained<NSTextField>,
    message: Retained<NSTextField>,
}

struct Editor {
    editing: Option<EditedAlarm>,
    window: Retained<NSWindow>,
    time: Retained<NSDatePicker>,
    daily: Retained<NSButton>,
    enabled: Retained<NSButton>,
}

fn refresh_field<T: Copy + Eq>(draft: &mut Option<T>, input: T, previous: T, saved: T) -> T {
    // A matching external write does not commit the user's draft.
    if *draft != Some(input) {
        *draft = (input != previous).then_some(input);
    }
    draft.unwrap_or(saved)
}

impl Editor {
    fn alarm_id(&self) -> Option<Uuid> {
        self.editing.as_ref().map(|edit| edit.saved.id)
    }

    fn selected_time(&self) -> (u32, u32) {
        let seconds = self.time.dateValue().timeIntervalSince1970() as i64;
        let time = Offset::UTC.to_datetime(Timestamp::from_second(seconds).unwrap());
        (time.hour() as u32, time.minute() as u32)
    }

    fn refresh(&mut self, saved: &Alarm, locked: bool) {
        let picked = self.selected_time();
        let checked = self.enabled.state() != 0;
        let daily = self.daily.state() != 0;
        let Some(edit) = &mut self.editing else {
            return;
        };

        let time = refresh_field(
            &mut edit.draft_time,
            picked,
            (edit.saved.hour, edit.saved.minute),
            (saved.hour, saved.minute),
        );
        let enabled = refresh_field(
            &mut edit.draft_enabled,
            checked,
            edit.saved.enabled,
            saved.enabled,
        );
        let repeats = refresh_field(
            &mut edit.draft_repeats,
            daily,
            edit.saved.repeats,
            saved.repeats,
        );
        if picked != time {
            set_picker_time(&self.time, time.0, time.1);
        }
        if checked != enabled {
            self.enabled.setState(isize::from(enabled));
        }
        if daily != repeats {
            self.daily.setState(isize::from(repeats));
        }
        if saved.last_fired != edit.saved.last_fired {
            edit.details.setStringValue(&alarm_details(saved));
        }
        edit.saved.clone_from(saved);

        let pending_time = time != (saved.hour, saved.minute);
        let pending_enabled = enabled != saved.enabled;
        self.time.setEnabled(!locked || pending_time);
        self.enabled.setEnabled(!locked || pending_enabled);
        if !locked || (!pending_time && !pending_enabled) {
            edit.message.setStringValue(ns_string!(""));
        }
    }
}

fn alarm_details(alarm: &Alarm) -> Retained<NSString> {
    let last_fired = alarm
        .last_fired
        .map_or_else(|| "Never".into(), |d| d.to_string());
    NSString::from_str(&format!("Last fired: {last_fired}\nID: {}", alarm.id))
}

fn set_picker_time(picker: &NSDatePicker, hour: u32, minute: u32) {
    let anchor = date(1970, 1, 1).at(hour as i8, minute as i8, 0, 0);
    let seconds = Offset::UTC.to_timestamp(anchor).unwrap().as_second();
    picker.setDateValue(&NSDate::dateWithTimeIntervalSince1970(seconds as f64));
}

struct PortDialog {
    window: Retained<NSWindow>,
    port: Retained<NSTextField>,
    message: Retained<NSTextField>,
}

struct App {
    default_mcp_port: u16,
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
    menu_locks: RefCell<HashSet<Uuid>>,
    alert: RefCell<Option<AlarmWindow>>,
    editor: RefCell<Option<Editor>>,
}

impl App {
    fn lock_preference(&self) -> PreRingLock {
        PreRingLock::from_seconds(self.prefs.integerForKey(ns_string!("preRingLockSeconds")))
            .unwrap_or(PreRingLock::Off)
    }

    fn pre_ring_lock(&self) -> PreRingLock {
        if protection_enabled(&self.prefs) {
            self.lock_preference()
        } else {
            PreRingLock::Off
        }
    }

    fn locked_alarms(&self, now: &ZonedDateTime) -> HashSet<Uuid> {
        let lock = self.pre_ring_lock();
        if lock == PreRingLock::Off {
            return HashSet::new();
        }
        self.alarms
            .borrow()
            .iter()
            .filter(|alarm| lock.is_locked(alarm, now))
            .map(|alarm| alarm.id)
            .collect()
    }

    fn can_change_timing(&self, alarms_locked: bool) -> bool {
        self.phase.get() == Phase::Idle && protection_enabled(&self.prefs) && !alarms_locked
    }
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
        fn should_terminate(&self, app: &NSApplication) -> NSApplicationTerminateReply {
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
            let now = ZonedDateTime::now();
            if !state.locked_alarms(&now).is_empty() {
                return NSApplicationTerminateReply::TerminateCancel;
            }
            let next = alarm::next_alarm(&state.alarms.borrow(), &now).map(Alarm::time);
            let Some(time) = next else { return NSApplicationTerminateReply::TerminateNow };

            let prompt = app_alert(app);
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
                if !state.phase.get().protected()
                    && state.locked_alarms(&ZonedDateTime::now()).is_empty()
                {
                    return NSApplicationTerminateReply::TerminateNow;
                }
            }
            NSApplicationTerminateReply::TerminateCancel
        }
    }

    unsafe impl NSMenuDelegate for Delegate {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            if let Some(item) = menu.itemWithTitle(&NSString::from_str(LAUNCH_AT_LOGIN_TITLE)) {
                item.setState(isize::from(launch_at_login_enabled()));
            }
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

        #[unsafe(method(toggleLaunchAtLogin:))]
        fn toggle_launch_at_login(&self, item: &NSMenuItem) {
            if self.ivars().alert.borrow().is_some() {
                return;
            }
            if let Err(error) = set_launch_at_login(item.state() == 0) {
                let alert = app_alert(&NSApplication::sharedApplication(self.mtm()));
                alert.setMessageText(ns_string!("Could not update Launch at Login"));
                alert.setInformativeText(&NSString::from_str(&error));
                alert.addButtonWithTitle(ns_string!("OK"));
                show(&alert.window());
                alert.runModal();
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
                Ok(port) => self.start_mcp(port.get()),
                Err(_) => {
                    dialog.message.setStringValue(ns_string!("Enter a port number from 1 to 65535."));
                    unsafe { dialog.port.selectText(None); }
                }
            }
        }

        #[unsafe(method(toggleProtection:))]
        fn toggle_protection(&self, _: &NSMenuItem) {
            let state = self.ivars();
            if state.phase.get() == Phase::Idle && state.locked_alarms(&ZonedDateTime::now()).is_empty() {
                state.prefs.setBool_forKey(protection_enabled(&state.prefs), ns_string!("alarmProtectionDisabled"));
                self.refresh_menu();
            }
        }

        #[unsafe(method(setPreRingLock:))]
        fn set_pre_ring_lock(&self, item: &NSMenuItem) {
            let state = self.ivars();
            let Some(lock) = PreRingLock::from_seconds(item.tag()) else { return };
            if state.phase.get() != Phase::Idle || !protection_enabled(&state.prefs) {
                return;
            }
            if lock < state.lock_preference() && !state.locked_alarms(&ZonedDateTime::now()).is_empty() {
                return;
            }
            state.prefs.setInteger_forKey(lock as isize, ns_string!("preRingLockSeconds"));
            self.refresh_menu();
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
                    a.enabled = item.state() == 0;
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
            let (hour, minute) = editor.selected_time();
            let repeats = editor.daily.state() != 0;
            let enabled = editor.enabled.state() != 0;
            if let Some(edit) = &editor.editing {
                let update = UpdateAlarm::from_editor(&edit.saved, hour, minute, repeats, enabled);
                if !update.is_empty()
                    && let Err(error) = self.change_alarm(update.id, |a| update.apply(a))
                {
                    edit.message.setStringValue(&NSString::from_str(&error));
                    self.ivars().editor.replace(Some(editor));
                    return;
                }
            } else {
                self.insert_alarm(Alarm::new(hour, minute, repeats, enabled));
            }
            editor.window.close();
        }

        #[unsafe(method(editorFieldChanged:))]
        fn editor_field_changed(&self, _: &NSControl) {
            self.refresh_editor(&self.ivars().menu_locks.borrow());
        }
    }
);

fn launch_at_login_enabled() -> bool {
    unsafe { SMAppService::mainAppService().status() == SMAppServiceStatus::Enabled }
}

fn apply_launch_at_login(
    enabled: bool,
    mut status: impl FnMut() -> SMAppServiceStatus,
    register: impl FnOnce() -> Result<(), String>,
    unregister: impl FnOnce() -> Result<(), String>,
    open_settings: impl FnOnce(),
) -> Result<(), String> {
    let mut current = status();
    if enabled {
        let result = if matches!(
            current,
            SMAppServiceStatus::Enabled | SMAppServiceStatus::RequiresApproval
        ) {
            Ok(())
        } else {
            let res = register();
            current = status();
            res
        };
        match current {
            SMAppServiceStatus::Enabled => Ok(()),
            SMAppServiceStatus::RequiresApproval => {
                open_settings();
                Ok(())
            }
            _ => result,
        }
    } else {
        if current == SMAppServiceStatus::NotRegistered {
            return Ok(());
        }
        unregister().or_else(|err| {
            if status() == SMAppServiceStatus::NotRegistered {
                Ok(())
            } else {
                Err(err)
            }
        })
    }
}

fn set_launch_at_login(enabled: bool) -> Result<(), String> {
    let service = unsafe { SMAppService::mainAppService() };
    apply_launch_at_login(
        enabled,
        || unsafe { service.status() },
        || {
            unsafe { service.registerAndReturnError() }
                .map_err(|err| err.localizedDescription().to_string())
        },
        || {
            unsafe { service.unregisterAndReturnError() }
                .map_err(|err| err.localizedDescription().to_string())
        },
        || unsafe { SMAppService::openSystemSettingsLoginItems() },
    )
}

fn app_alert(app: &NSApplication) -> Retained<NSAlert> {
    let alert = NSAlert::new(app.mtm());
    // The default alert icon can become generic if the running app bundle moves.
    if let Some(icon) = app.applicationIconImage() {
        unsafe { alert.setIcon(Some(&icon)) };
    }
    alert
}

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
        default_mcp_port: u16,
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
            default_mcp_port,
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
            menu_locks: RefCell::default(),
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
        let state = self.ivars();
        let wall = ZonedDateTime::now();
        let index = {
            let mut alarms = state.alarms.borrow_mut();
            let index = alarms
                .iter()
                .position(|a| a.id == id)
                .ok_or("Alarm not found")?;
            let original = &alarms[index];
            let mut candidate = original.clone();
            edit(&mut candidate)?;
            state
                .pre_ring_lock()
                .check_change(original, Some(&candidate), &wall)?;
            alarms[index] = candidate;
            index
        };
        // An edit to the current minute must ring even if that minute ends during validation.
        self.update_at(true, &wall);
        Ok(state.alarms.borrow()[index].clone())
    }

    fn remove_alarm(&self, id: Uuid) -> Result<Alarm, String> {
        let state = self.ivars();
        let mut alarms = state.alarms.borrow_mut();
        let index = alarms
            .iter()
            .position(|a| a.id == id)
            .ok_or("Alarm not found")?;
        state
            .pre_ring_lock()
            .check_change(&alarms[index], None, &ZonedDateTime::now())?;
        let removed = alarms.remove(index);
        drop(alarms);
        let editor = state
            .editor
            .borrow_mut()
            .take_if(|editor| editor.alarm_id() == Some(id));
        if let Some(editor) = editor {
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
        self.update_at(schedule_changed, &ZonedDateTime::now());
    }

    fn update_at(&self, schedule_changed: bool, wall: &ZonedDateTime) {
        let state = self.ivars();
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
        self.refresh_title(wall);
        if state.phase.get() != next {
            self.enter(next, now);
            return;
        }
        if changed {
            self.refresh();
        } else {
            let locked = state.locked_alarms(wall);
            if *state.menu_locks.borrow() != locked {
                self.rebuild_menu(locked);
            }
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
                .setStringValue(&NSString::from_str(&alert_text(next, wall, now)));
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

    fn mcp_port(&self) -> u16 {
        u16::try_from(self.ivars().prefs.integerForKey(ns_string!("mcpPort")))
            .ok()
            .and_then(NonZeroU16::new)
            .map_or(self.ivars().default_mcp_port, NonZeroU16::get)
    }

    fn start_mcp(&self, port: u16) {
        let state = self.ivars();
        match mcp::start(port) {
            Ok((port, server)) => {
                *state.mcp.borrow_mut() = Some(server);
                state
                    .prefs
                    .setInteger_forKey(port as isize, ns_string!("mcpPort"));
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
        if state.can_change_timing(!state.locked_alarms(&ZonedDateTime::now()).is_empty()) {
            let mut timing = WakeTiming::load(&state.prefs);
            change(&mut timing);
            timing.save(&state.prefs);
            self.refresh_menu();
        }
    }

    fn settings_menu(&self, alarms_locked: bool) -> Retained<NSMenu> {
        let state = self.ivars();
        let settings = NSMenu::new(self.mtm());
        settings.setAutoenablesItems(false);
        settings.setDelegate(Some(ProtocolObject::from_ref(self)));

        let launch_item = self.item(
            &settings,
            LAUNCH_AT_LOGIN_TITLE,
            Some(sel!(toggleLaunchAtLogin:)),
            None,
        );
        launch_item.setEnabled(state.alert.borrow().is_none());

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
        item.setEnabled(idle && !alarms_locked);

        let editable = idle && protection;
        let lock = state.lock_preference();
        let choices = NSMenu::new(self.mtm());
        choices.setAutoenablesItems(false);
        for (option, label) in PreRingLock::OPTIONS {
            let item = self.item(&choices, label, Some(sel!(setPreRingLock:)), None);
            item.setTag(option as isize);
            item.setState(isize::from(option == lock));
            item.setEnabled(editable && (!alarms_locked || option >= lock));
        }
        let item = self.item(&settings, "Lock Alarms Before Ringing", None, None);
        item.setSubmenu(Some(&choices));
        item.setEnabled(editable);

        let timing = WakeTiming::load(&state.prefs);
        let timing_editable = state.can_change_timing(alarms_locked);
        for (title, options, selected, action, enabled) in [
            (
                "Wake-Up Check Delay",
                WakeTiming::DELAYS,
                timing.delay_secs,
                sel!(setCheckDelay:),
                timing_editable,
            ),
            (
                "Wake-Up Check Timeout",
                WakeTiming::TIMEOUTS,
                timing.timeout_secs,
                sel!(setCheckTimeout:),
                timing_editable && timing.delay_secs != 0,
            ),
        ] {
            let choices = NSMenu::new(self.mtm());
            choices.setAutoenablesItems(false);
            for &seconds in options {
                let label = match seconds {
                    0 => "Off".into(),
                    s if s % 60 == 0 => format!("{} min", s / 60),
                    s => format!("{s} sec"),
                };
                let item = self.item(&choices, &label, Some(action), None);
                item.setTag(seconds as isize);
                item.setState(isize::from(seconds == selected));
                item.setEnabled(enabled);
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
        self.rebuild_menu(self.ivars().locked_alarms(&ZonedDateTime::now()));
    }

    fn rebuild_menu(&self, locked: HashSet<Uuid>) {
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
        delete.setAutoenablesItems(false);
        for alarm in sorted {
            let frequency = if alarm.repeats { "daily" } else { "once" };
            let is_locked = locked.contains(&alarm.id);
            let lock_suffix = if is_locked { " · locked" } else { "" };
            let title = format!("{} · {frequency}{lock_suffix}", alarm.time());
            self.item(menu, &title, Some(sel!(toggleAlarm:)), Some(alarm))
                .setEnabled(!is_locked);
            self.item(&edit, &title, Some(sel!(editAlarm:)), Some(alarm));
            self.item(&delete, &title, Some(sel!(deleteAlarm:)), Some(alarm))
                .setEnabled(!is_locked);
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
            .setSubmenu(Some(&self.settings_menu(!locked.is_empty())));
        self.item(menu, "Help", Some(sel!(openHelp:)), None);
        let quit = unsafe {
            menu.addItemWithTitle_action_keyEquivalent(
                ns_string!("Quit"),
                Some(sel!(terminate:)),
                ns_string!("q"),
            )
        };
        let can_quit = !state.phase.get().protected() && locked.is_empty();
        quit.setEnabled(can_quit);
        if !can_quit && state.confirming_quit.get() {
            NSApplication::sharedApplication(mtm).stopModalWithCode(NSModalResponseCancel);
        }
        self.refresh_editor(&locked);
        state.menu_locks.replace(locked);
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
        let app = NSApplication::sharedApplication(mtm);
        // A running modal blocks the alarm's Stop button; abortModal throws an ObjC exception across Rust frames.
        if app.modalWindow().is_some() {
            app.stopModalWithCode(NSModalResponseCancel);
        }
        show(&window);
        self.ivars().alert.replace(Some(AlarmWindow {
            window: Retained::into_super(window),
            clock,
        }));
    }

    fn open_editor(&self, alarm: Option<Alarm>) {
        let editors = &self.ivars().editor;
        let existing = editors
            .borrow()
            .as_ref()
            .filter(|editor| {
                editor.window.isVisible() && editor.alarm_id() == alarm.as_ref().map(|a| a.id)
            })
            .map(|editor| editor.window.clone());
        if let Some(window) = existing {
            self.show_form(&window);
            return;
        }
        let editor = self.make_editor(alarm);
        let window = editor.window.clone();
        if let Some(previous) = editors.replace(Some(editor)) {
            previous.window.close();
        }
        self.refresh_editor(&self.ivars().locked_alarms(&ZonedDateTime::now()));
        self.show_form(&window);
    }

    fn refresh_editor(&self, locked: &HashSet<Uuid>) {
        let state = self.ivars();
        // Updating a focused control can send its AppKit action synchronously.
        let Some(mut editor) = state.editor.take() else {
            return;
        };
        let saved = editor.alarm_id().and_then(|id| {
            state
                .alarms
                .borrow()
                .iter()
                .find(|alarm| alarm.id == id)
                .cloned()
        });
        if let Some(saved) = saved {
            editor.refresh(&saved, locked.contains(&saved.id));
        }
        state.editor.replace(Some(editor));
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
        let height = if original.is_some() { 276. } else { 174. };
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
        set_picker_time(&time, hour, minute);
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
        let editing = original.map(|alarm| {
            let fields: [&NSControl; 3] = [&time, &daily, &enabled];
            for field in fields {
                unsafe {
                    field.setTarget(Some(self));
                    field.setAction(Some(sel!(editorFieldChanged:)));
                }
            }
            let label = NSTextField::wrappingLabelWithString(&alarm_details(&alarm), mtm);
            label.setFont(Some(&NSFont::systemFontOfSize(11.)));
            label.setTextColor(Some(&NSColor::secondaryLabelColor()));
            label.setSelectable(true);
            label.setFrame(rect(24., 112., 292., 34.));
            view.addSubview(&label);

            let message = NSTextField::wrappingLabelWithString(ns_string!(""), mtm);
            message.setFrame(rect(24., 58., 292., 46.));
            view.addSubview(&message);
            EditedAlarm {
                saved: alarm,
                draft_time: None,
                draft_enabled: None,
                draft_repeats: None,
                details: label,
                message,
            }
        });
        let action = if editing.is_some() { "Save" } else { "Add" };
        let save = self.button(action, sel!(saveAlarm:), rect(198., 16., 118., 32.), &view);
        save.setKeyEquivalent(ns_string!("\r"));
        Editor {
            editing,
            window,
            time,
            daily,
            enabled,
        }
    }
}

pub fn run(prefs: Retained<NSUserDefaults>, default_mcp_port: u16) -> Result<(), String> {
    let mtm = MainThreadMarker::new().expect("AppKit runs on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let delegate = Delegate::new(mtm, prefs, default_mcp_port).inspect_err(|message| {
        app.finishLaunching();
        let alert = app_alert(&app);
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

#[cfg(test)]
#[path = "../tests/unit/lib.rs"]
mod tests;
