use std::{panic::catch_unwind, path::PathBuf, process};

use dispatch2::DispatchQueue;
use jiff::{Timestamp, tz::Offset};
use objc2::{MainThreadMarker, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationTerminateReply, NSButton, NSDatePicker, NSMenuItem,
};
use objc2_foundation::{NSData, NSString, NSUserDefaults, ns_string};
use serde_json::{Value, json};
use uuid::Uuid;

pub fn schedule_check(directory: PathBuf, prefs: &NSUserDefaults) {
    // Bound the child even if AppKit never reaches its event loop.
    unsafe { libc::alarm(10) };
    let id = Uuid::new_v4();
    let hour = (Offset::UTC.to_datetime(Timestamp::now()).hour() + 3) % 24;
    let schedule =
        json!([{"id": id, "hour": hour, "minute": 0, "enabled": false, "repeats": true}]);
    let data = NSData::with_bytes(&serde_json::to_vec(&schedule).unwrap());
    unsafe { prefs.setObject_forKey(Some(&data), ns_string!("alarms")) };

    DispatchQueue::main().exec_async(move || {
        let result = catch_unwind(|| {
            check_actions(&super::support::preferences(&directory), id);
            println!("Menu checks passed");
        });
        process::exit(i32::from(result.is_err()));
    });
}

fn check_actions(prefs: &NSUserDefaults, id: Uuid) {
    let mtm = MainThreadMarker::new().unwrap();
    let app = NSApplication::sharedApplication(mtm);
    let delegate = app.delegate().unwrap();
    let send = |action, sender: &NSMenuItem| {
        assert!(unsafe {
            app.sendAction_to_from(action, Some((*delegate).as_ref()), Some(sender))
        });
    };
    let read = |key: &NSString| {
        serde_json::from_slice::<Value>(&prefs.dataForKey(key).unwrap().to_vec()).unwrap()
    };

    // A checked item can outlive the update that already disabled the alarm.
    let alarm = NSMenuItem::new(mtm);
    unsafe { alarm.setRepresentedObject(Some(&NSString::from_str(&id.to_string()))) };
    alarm.setState(1);
    send(sel!(toggleAlarm:), &alarm);
    assert_eq!(read(ns_string!("alarms"))[0]["enabled"], false);

    send(sel!(editAlarm:), &alarm);
    let editor = app
        .windows()
        .to_vec()
        .into_iter()
        .find(|w| w.title().isEqualToString(ns_string!("Edit Alarm")))
        .unwrap();
    let fields = editor.contentView().unwrap().subviews().to_vec();
    let picker = fields
        .iter()
        .find_map(|view| view.downcast_ref::<NSDatePicker>())
        .unwrap();
    let button = |title: &NSString| {
        fields
            .iter()
            .filter_map(|view| view.downcast_ref::<NSButton>())
            .find(|b| b.title().isEqualToString(title))
            .unwrap()
    };
    let saved_time = picker.dateValue();
    let draft_time = saved_time.dateByAddingTimeInterval(60.);
    picker.setDateValue(&draft_time);
    unsafe { button(ns_string!("Repeat every day")).performClick(None) };

    alarm.setState(0);
    send(sel!(toggleAlarm:), &alarm);
    assert_eq!(read(ns_string!("alarms"))[0]["enabled"], true);
    let enabled = button(ns_string!("Enabled"));
    assert_eq!(enabled.state(), 1);
    unsafe { enabled.performClick(None) };
    alarm.setState(1);
    send(sel!(toggleAlarm:), &alarm);
    alarm.setState(0);
    send(sel!(toggleAlarm:), &alarm);
    assert_eq!(read(ns_string!("alarms"))[0]["enabled"], true);
    assert_eq!(enabled.state(), 0, "an external edit overwrote the draft");
    unsafe { enabled.performClick(None) };

    let choice = NSMenuItem::new(mtm);
    choice.setTag(60);
    send(sel!(setCheckDelay:), &choice);
    choice.setTag(21600);
    send(sel!(setPreRingLock:), &choice);
    assert_eq!(prefs.integerForKey(ns_string!("preRingLockSeconds")), 21600);

    let reply: NSApplicationTerminateReply =
        unsafe { msg_send![&*delegate, applicationShouldTerminate: &*app] };
    assert_eq!(reply, NSApplicationTerminateReply::TerminateCancel);
    choice.setState(1);
    send(sel!(toggleProtection:), &choice);
    assert!(!prefs.boolForKey(ns_string!("alarmProtectionDisabled")));
    choice.setTag(0);
    send(sel!(setPreRingLock:), &choice);
    assert_eq!(prefs.integerForKey(ns_string!("preRingLockSeconds")), 21600);
    send(sel!(setCheckDelay:), &choice);
    choice.setTag(15);
    send(sel!(setCheckTimeout:), &choice);
    assert_eq!(
        read(ns_string!("wakeTiming")),
        json!({"delay_secs":60,"timeout_secs":90})
    );

    let save = button(ns_string!("Save"));
    unsafe { save.performClick(None) };
    let saved = read(ns_string!("alarms"));
    assert_eq!(saved[0]["minute"], 0);
    assert_eq!(saved[0]["repeats"], true);
    assert!(editor.isVisible());
    assert!(picker.dateValue().isEqualToDate(&draft_time));
    picker.setDateValue(&saved_time);
    unsafe { save.performClick(None) };
    assert!(!editor.isVisible());
    let saved = read(ns_string!("alarms"));
    assert_eq!(saved[0]["repeats"], false);
    assert_eq!(saved[0]["enabled"], true);
}
