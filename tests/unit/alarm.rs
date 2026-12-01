use super::*;
use jiff::ToSpan;
use jiff::civil::date;
use jiff::tz::TimeZone;

#[test]
fn saved_alarms_keep_unique_stable_ids_across_reloads() {
    let fixed = Uuid::from_u128(17);
    let mut row = serde_json::json!({"hour": 7, "minute": 30, "repeats": false, "enabled": true});
    let missing = row.clone();
    row["id"] = serde_json::json!(fixed);
    let raw = serde_json::json!([row, row, missing]);
    let (alarms, changed) = decode_schedule(&serde_json::to_vec(&raw).unwrap()).unwrap();
    assert!(changed);
    assert_eq!(alarms[0].id, fixed);
    assert_eq!(alarms.iter().map(|a| a.id).collect::<HashSet<_>>().len(), 3);
    let (_, changed_again) = decode_schedule(&serde_json::to_vec(&alarms).unwrap()).unwrap();
    assert!(!changed_again);
}

#[test]
fn next_alarm_handles_skipped_and_repeated_local_times() {
    let zone = TimeZone::get("America/New_York").unwrap();
    let alarms = [Alarm::new(2, 30, true, true), Alarm::new(3, 15, true, true)];
    let spring = zone
        .to_zoned_datetime(date(2026, 3, 8).at(1, 59, 0, 0))
        .unwrap();
    assert_eq!(next_alarm(&alarms, &spring).unwrap().id, alarms[1].id);
    let mut alarms = [Alarm::new(1, 15, true, true), Alarm::new(2, 0, true, true)];
    let fall = zone
        .to_ambiguous_zoned_datetime(date(2026, 11, 1).at(1, 55, 0, 0))
        .earlier()
        .unwrap();
    assert_eq!(next_alarm(&alarms, &fall).unwrap().id, alarms[0].id);
    alarms[0].last_fired = Some(fall.date());
    assert_eq!(next_alarm(&alarms, &fall).unwrap().id, alarms[1].id);
}

#[test]
fn last_fired_keeps_its_nullable_date_schema() {
    let schema = serde_json::to_value(schemars::schema_for!(Alarm)).unwrap();
    let field = &schema["properties"]["last_fired"];
    assert_eq!(field["type"], serde_json::json!(["string", "null"]));
    assert_eq!(field["format"], "date");
}

#[test]
fn saving_the_editor_keeps_its_chosen_time_and_concurrent_changes_to_other_fields() {
    let mut alarm = Alarm::new(7, 0, true, true);
    let edit = UpdateAlarm::from_editor(&alarm, 7, 30, true, true);
    alarm.hour = 9;
    alarm.enabled = false;
    edit.apply(&mut alarm).unwrap();
    assert_eq!((alarm.hour, alarm.minute, alarm.enabled), (7, 30, false));
}

#[test]
fn coincident_daily_and_one_shot_fire_once_and_skip_missed_minutes() {
    let mut alarms = [true, false].map(|repeats| Alarm::new(7, 15, repeats, true));
    let today = date(2026, 12, 1);
    let at = today.at(7, 15, 2, 0);
    assert!(!take_due(
        &mut alarms,
        today.yesterday().unwrap().at(7, 16, 0, 0)
    ));
    assert!(serde_json::to_value(&alarms[0]).unwrap()["last_fired"].is_null());
    assert!(take_due(&mut alarms, at));
    assert!(!alarms[1].enabled);
    let saved = serde_json::to_value(&alarms).unwrap();
    assert_eq!(saved[0]["last_fired"], "2026-12-01");
    let mut restored: Vec<Alarm> = serde_json::from_value(saved).unwrap();
    assert!(!take_due(&mut restored, at));
    assert!(take_due(&mut restored, at.tomorrow().unwrap()));
}

#[test]
fn editing_a_fired_alarm_only_rearms_it_when_the_time_changes() {
    let mut alarm = Alarm::new(7, 0, true, true);
    let now = date(2026, 12, 1).at(7, 0, 0, 0);
    assert!(take_due(std::slice::from_mut(&mut alarm), now));
    let id = alarm.id;
    let update = |minute| UpdateAlarm {
        id,
        hour: None,
        minute: Some(minute),
        repeats: Some(false),
        enabled: None,
    };
    assert!(update(60).apply(&mut alarm).is_err());
    assert!(alarm.repeats);
    update(0).apply(&mut alarm).unwrap();
    assert!(!take_due(std::slice::from_mut(&mut alarm), now));
    update(5).apply(&mut alarm).unwrap();
    assert!(take_due(
        std::slice::from_mut(&mut alarm),
        now + 5.minutes()
    ));
    assert!(!alarm.enabled);
}
