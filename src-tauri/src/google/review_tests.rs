//! Points of the independent review: each of these failed before its fix.

use notedeck_types::add_days;
use notedeck_types::calendar::{EventSave, EventScope};
use notedeck_types::google::{Answer, QuestionKind};
use serde_json::{json, Value};

use super::calendar_tests::{Rig, ME, TEAM};
use super::calendar_view::{self, local_offset};
use super::calendar_write_tests::*;
use super::fake::{calendar_entry, Fault};
use super::store::Store;
use super::*;

fn patch_google(rig: &Rig, id: &str, fields: Value) {
    rig.api().change(ME, id, fields);
}

fn weekly_rule() -> Value {
    json!({ "recurrence": ["RRULE:FREQ=WEEKLY;COUNT=3"] })
}

// 1
#[test]
fn a_single_event_that_became_a_series_is_not_changed_or_deleted_as_a_whole() {
    let rig = rig_with(|r| vec![mine(r, "a", "Once", 1), mine(r, "b", "Also once", 1)]);
    edit(&rig, "a", |f| f.title = "Renamed".into());
    delete(&rig, "b", EventScope::This);
    patch_google(&rig, "a", weekly_rule());
    patch_google(&rig, "b", weekly_rule());
    push(&rig);
    assert!(writes(&rig).is_empty(), "{:?}", writes(&rig));
    assert_eq!(questions(&rig).len(), 2);
    assert!(questions(&rig).iter().all(|q| q.kind == QuestionKind::EventRepeatChanged && !q.can_use_note));
    answer(&rig, Answer::LetGo);
    answer(&rig, Answer::LetGo);
    assert_eq!(queued(&rig), 0);
}

// 1, the reverse cases
#[test]
fn a_change_of_a_whole_series_asks_when_the_rule_is_not_the_one_seen() {
    for new_rule in [json!({ "recurrence": ["RRULE:FREQ=DAILY;COUNT=9"] }), json!({ "recurrence": null })] {
        let rig = rig_with(|r| vec![daily(r)]);
        edit_as(&rig, "r_1", EventScope::All, None, |f| f.title = "Every".into());
        patch_google(&rig, "r", new_rule.clone());
        push(&rig);
        assert!(writes(&rig).is_empty(), "{new_rule} {:?}", writes(&rig));
        assert_eq!(questions(&rig)[0].kind, QuestionKind::EventRepeatChanged);
        answer(&rig, Answer::UseNote);
        push(&rig);
        assert_eq!((writes(&rig).len(), queued(&rig)), (1, 0), "{new_rule}");
    }
    // Deleting a series that does not repeat any more asks as well.
    let rig = rig_with(|r| vec![daily(r)]);
    delete(&rig, "r_1", EventScope::All);
    patch_google(&rig, "r", json!({ "recurrence": null }));
    push(&rig);
    assert!(writes(&rig).is_empty());
    assert_eq!(questions(&rig).len(), 1);
}

// 2
#[test]
fn deleting_again_takes_the_new_answer_and_drops_the_old_question() {
    let rig = rig_with(|r| vec![with_guests(mine(r, "a", "Invite", 1), &["bo@example.com"]), with_guests(mine(r, "b", "Other", 1), &["bo@example.com"])]);
    let mut save = opened(&rig, "a", EventScope::This);
    save.notify = Some(true);
    rig.gate().delete_event(&save).unwrap();
    save.notify = Some(false);
    rig.gate().delete_event(&save).unwrap();
    assert_eq!(queued(&rig), 1);
    push(&rig);
    assert_eq!(writes(&rig)[0].send_updates, "none");
    // While it is being asked about.
    let mut save = opened(&rig, "b", EventScope::This);
    save.notify = Some(true);
    rig.gate().delete_event(&save).unwrap();
    patch_google(&rig, "b", json!({ "summary": "Changed" }));
    push(&rig);
    let old = questions(&rig).remove(0);
    // The new title is read, so that it is what the user sees when deleting again.
    rig.sync().unwrap();
    let mut again = opened(&rig, "b", EventScope::This);
    again.notify = Some(false);
    rig.gate().delete_event(&again).unwrap();
    assert!(questions(&rig).is_empty());
    assert!(rig.gate().answer_event(old.id, &old.revision, &Answer::DeleteInGoogle).is_err());
    push(&rig);
    let last = writes(&rig).pop().unwrap();
    assert_eq!((last.method.as_str(), last.send_updates.as_str()), ("DELETE", "none"));
    assert_eq!(queued(&rig), 0);
}

// 2
#[test]
fn the_last_answer_about_emails_wins_for_edits_too() {
    let rig = rig_with(|r| vec![with_guests(mine(r, "a", "Invite", 1), &["bo@example.com"])]);
    edit_as(&rig, "a", EventScope::This, Some(true), |f| f.title = "One".into());
    edit_as(&rig, "a", EventScope::This, Some(false), |f| f.place = "Here".into());
    push(&rig);
    assert_eq!(writes(&rig).iter().map(|w| w.send_updates.as_str()).collect::<Vec<_>>(), ["none"]);
    // Also when the first one may already be on its way.
    rig.sync().unwrap();
    edit_as(&rig, "a", EventScope::This, Some(true), |f| f.title = "Two".into());
    rig.api().write_faults.push(("PATCH", Fault::HangUp));
    assert!(rig.fetch_missing().is_err());
    edit_as(&rig, "a", EventScope::This, Some(false), |f| f.place = "There".into());
    let before = writes(&rig).len();
    push(&rig);
    let after = writes(&rig);
    assert!(after.len() > before && after[before..].iter().all(|w| w.send_updates == "none"), "{after:?}");
}

fn shared(rig: &Rig, id: &str, role: &str) {
    let mut entry = calendar_entry(id, id, false, true);
    entry["accessRole"] = role.into();
    rig.api().list.push(entry);
}

// 3
#[test]
fn only_events_the_account_or_its_own_calendar_organises_are_editable() {
    let rig = Rig::new();
    const OWN: &str = "own@group.calendar.google.com";
    const BOSS: &str = "boss@example.com";
    shared(&rig, OWN, "owner");
    shared(&rig, BOSS, "writer");
    let by = |id: &str, who: &str| {
        let mut e = mine(&rig, id, id, 1);
        e["organizer"] = json!({ "email": who });
        e
    };
    // Google says `self` for all of these but "upper": the organizer is the calendar.
    rig.put(BOSS, by("boss", BOSS));
    rig.put(OWN, by("club", OWN));
    rig.put(ME, by("upper", "Ada@Example.com"));
    rig.put(ME, by("invited", BOSS));
    rig.sync().unwrap();
    let editable = |c: &str, id: &str| rig.detail(c, id).unwrap().editable;
    assert_eq!((editable(BOSS, "boss"), editable(OWN, "club"), editable(ME, "upper"), editable(ME, "invited")), (false, true, true, false));
    assert!(!rig.detail(BOSS, "boss").unwrap().read_only.is_empty());
    assert!(rig.gate().draft(BOSS, "boss", EventScope::This, &local_offset).is_err());
    // New events only go where they stay editable.
    let calendars = rig.gate().new_event(&rig.day(1), None, &local_offset).unwrap().calendars;
    let mut ids: Vec<&str> = calendars.iter().map(|c| c.id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, [ME, TEAM, OWN]);
    // Checked again against what Google has when it is sent.
    let save = EventSave { id: Some("upper".into()), ..opened(&rig, "upper", EventScope::This) };
    let mut save = save;
    save.form.title = "Mine?".into();
    rig.gate().save(&save, &local_offset).unwrap();
    patch_google(&rig, "upper", json!({ "organizer": { "email": BOSS } }));
    push(&rig);
    assert!(writes(&rig).is_empty());
}

// 3
#[test]
fn an_omitted_guest_list_is_asked_about_never_taken_for_none() {
    let rig = rig_with(|r| {
        let guests: Vec<String> = (0..130).map(|i| format!("g{i}@example.com")).collect();
        vec![with_guests(mine(r, "a", "Town hall", 1), &guests.iter().map(String::as_str).collect::<Vec<_>>())]
    });
    let draft = rig.gate().draft(ME, "a", EventScope::This, &local_offset).unwrap();
    assert!(draft.ask_guests);
    let mut save = opened(&rig, "a", EventScope::This);
    save.form.title = "Hall".into();
    save.notify = None;
    assert!(rig.gate().save(&save, &local_offset).is_err());
}

fn occurrence_cancelled(rig: &Rig, n: i64) {
    let original = rig.api().get(ME, &format!("r_{n}")).unwrap()["start"].clone();
    rig.put(ME, json!({ "id": format!("r_{n}"), "status": "cancelled", "recurringEventId": "r", "originalStartTime": original }));
}

// 4
#[test]
fn an_occurrence_is_only_offered_again_when_it_is_really_gone() {
    let asked = |change: &dyn Fn(&Rig)| {
        let rig = rig_with(|r| vec![daily(r)]);
        edit(&rig, "r_2", |f| f.title = "Kept".into());
        change(&rig);
        push(&rig);
        let q = questions(&rig).remove(0);
        assert_eq!(q.kind, QuestionKind::EventDeleted);
        (q.can_create_again, q.detail)
    };
    // Cancelled, and nothing else of the series at that time: gone.
    let (again, detail) = asked(&|rig| occurrence_cancelled(rig, 2));
    assert!(again, "{detail}");
    assert!(detail.contains("single event"), "{detail}");
    // The series is still there, but its occurrences are other ones now: Google knows no r_2.
    assert!(!asked(&|rig| patch_google(rig, "r", json!({ "recurrence": ["RRULE:FREQ=DAILY;COUNT=2"] }))).0);
    // Re-timed: the old one is called cancelled, but the series has one close by.
    let (again, _) = asked(&|rig| {
        occurrence_cancelled(rig, 2);
        let later = |end: &str| {
            let at = rig.api().get(ME, "r").unwrap()[end]["dateTime"].as_str().unwrap().to_string();
            (chrono::DateTime::parse_from_rfc3339(&at).unwrap() + chrono::Duration::hours(2)).to_rfc3339()
        };
        let (start, end) = (later("start"), later("end"));
        patch_google(rig, "r", json!({ "start": { "dateTime": start }, "end": { "dateTime": end } }));
    });
    assert!(!again);
    // The whole series is gone.
    assert!(asked(&|rig| rig.api().delete(ME, "r")).0);
    // A deletion of an occurrence of a series that is gone is simply done.
    let rig = rig_with(|r| vec![daily(r)]);
    delete(&rig, "r_2", EventScope::This);
    rig.api().delete(ME, "r");
    push(&rig);
    assert_eq!((queued(&rig), writes(&rig).len()), (0, 0));
}

// 5
#[test]
fn an_edit_folded_in_while_the_event_is_read_survives() {
    // Google has the value already: nothing to write, but the newer edit must stay.
    let rig = rig_with(|r| vec![mine(r, "a", "Old", 1)]);
    edit(&rig, "a", |f| f.title = "Same".into());
    patch_google(&rig, "a", json!({ "summary": "Same" }));
    let mut newer = opened(&rig, "a", EventScope::This);
    newer.form.title = "Newest".into();
    let google = rig.google.clone();
    rig.api().before_get = Some(Box::new(move |_| {
        calendar_sync::Gate::new(&google).unwrap().unwrap().save(&newer, &local_offset).unwrap();
    }));
    push(&rig);
    push(&rig);
    assert!(questions(&rig).is_empty(), "{:?}", questions(&rig));
    assert_eq!((at_google(&rig, "a")["summary"].as_str(), queued(&rig)), (Some("Newest"), 0));
    // A refusal is about what was read: the newer edit is not marked with it unsent.
    rig.sync().unwrap();
    edit(&rig, "a", |f| f.title = "Refused".into());
    let mut newer = opened(&rig, "a", EventScope::This);
    newer.form.place = "Added".into();
    let google = rig.google.clone();
    rig.api().before_get = Some(Box::new(move |c| {
        calendar_sync::Gate::new(&google).unwrap().unwrap().save(&newer, &local_offset).unwrap();
        c.change(ME, "a", json!({ "eventType": "birthday" }));
    }));
    push(&rig);
    let op = rig.store(|s, sub| s.ops(sub).unwrap().remove(0));
    assert_eq!((op.state.as_str(), op.data.fields.place.is_some()), ("pending", true));
}

/// Put a row for another account into every table that has accounts.
fn plant(store: &Store) -> Vec<String> {
    let tables: Vec<String> = store
        .conn
        .prepare("SELECT m.name FROM sqlite_master m JOIN pragma_table_info(m.name) c ON c.name = 'sub' WHERE m.type = 'table' AND m.name <> 'account'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for t in &tables {
        let columns: Vec<String> = store
            .conn
            .prepare(&format!("SELECT name FROM pragma_table_info('{t}') WHERE \"notnull\" = 1 AND dflt_value IS NULL AND name <> 'sub'"))
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let names: String = columns.iter().map(|c| format!(", \"{c}\"")).collect();
        let values: String = columns.iter().map(|_| ", 0").collect();
        store.conn.execute(&format!("INSERT INTO {t} (sub{names}) VALUES ('stranger'{values})"), []).unwrap();
    }
    tables
}

fn strangers(store: &Store, tables: &[String]) -> i64 {
    tables.iter().map(|t| store.conn.query_row(&format!("SELECT COUNT(*) FROM {t} WHERE sub = 'stranger'"), [], |r| r.get::<_, i64>(0)).unwrap()).sum()
}

// 6
#[test]
fn another_account_cannot_take_over_and_no_rows_of_another_stay() {
    let rig = rig_with(|r| vec![mine(r, "a", "Mine", 1)]);
    edit(&rig, "a", |f| f.title = "Waiting".into());
    let tables = plant(&Store::existing(rig.google.dir()).unwrap().unwrap());
    assert!(tables.len() > 8);
    rig.fake.set(|s| {
        s.sub = "200".into();
        s.email = "bob@example.com".into();
    });
    let error = rig.google.connect(super::calendar_tests::CALENDAR, &super::tests::browser).unwrap_err().to_string();
    assert_eq!(error, "You signed in as bob@example.com. Disconnect ada@example.com first");
    assert_eq!((rig.google.account().unwrap().unwrap().sub.as_str(), queued(&rig)), ("100", 1));
    assert!(rig.google.access_token("100").is_ok());
    // The same account reconnects as before, and strangers' rows go.
    rig.fake.set(|s| {
        s.sub = "100".into();
        s.email = ME.into();
    });
    rig.google.connect(super::calendar_tests::CALENDAR, &super::tests::browser).unwrap();
    assert_eq!(queued(&rig), 1);
    assert_eq!(strangers(&Store::existing(rig.google.dir()).unwrap().unwrap(), &tables), 0);
}

// 7
#[test]
fn nothing_is_counted_that_cannot_be_opened() {
    let rig = rig_with(|r| vec![mine(r, "a", "Mine", 1), mine(r, "b", "Too", 1)]);
    edit(&rig, "a", |f| f.title = "Here".into());
    edit(&rig, "b", |f| f.title = "Waits".into());
    patch_google(&rig, "a", json!({ "summary": "There" }));
    rig.api().write_faults.push(("PATCH", Fault::Status(500)));
    assert!(rig.fetch_missing().is_err());
    assert_eq!((rig.status().questions, rig.status().waiting, rig.status().calendar_blocked), (1, 2, 0));
    let mut store = Store::existing(rig.google.dir()).unwrap().unwrap();
    let mut account = store.account().unwrap().unwrap();
    account.scope = "openid email".into();
    store.set_account(&account).unwrap();
    assert!(calendar_sync::Gate::new(&rig.google).unwrap().is_none(), "nothing to open");
    assert_eq!((rig.status().questions, rig.status().waiting, rig.status().calendar_blocked), (0, 2, 2));
}

// 9
#[test]
fn a_series_asks_about_its_own_guests() {
    // Only one occurrence has guests: an email about the series would reach nobody.
    let rig = Rig::new();
    rig.put(ME, daily(&rig));
    let mut one = with_guests(mine(&rig, "r_1", "Standup", 2), &["bo@example.com"]);
    one["recurringEventId"] = "r".into();
    one["originalStartTime"] = one["start"].clone();
    rig.put(ME, one);
    rig.sync().unwrap();
    assert!(!rig.gate().draft(ME, "r_1", EventScope::All, &local_offset).unwrap().ask_guests);
    assert!(rig.gate().draft(ME, "r_1", EventScope::This, &local_offset).unwrap().ask_guests);
    // Out of reach, the series' guests are not known: asked when it is sent.
    rig.fake.route(|_| Some(super::fake::Reply { status: 0, headers: Vec::new(), body: Vec::new() }));
    assert!(!rig.gate().draft(ME, "r_1", EventScope::All, &local_offset).unwrap().ask_guests);
    edit_as(&rig, "r_1", EventScope::All, None, |f| f.title = "Every".into());
    back(&rig);
    patch_google(&rig, "r", with_guests(json!({}), &["cy@example.com"]));
    push(&rig);
    assert!(writes(&rig).is_empty());
    assert_eq!(questions(&rig)[0].kind, QuestionKind::EventGuests);
}

// 10
#[test]
fn a_deletion_is_held_against_what_was_on_screen() {
    let rig = rig_with(|r| vec![mine(r, "a", "On screen", 1)]);
    let shown = rig.detail(ME, "a").unwrap();
    // It changes, and is read, while the confirmation is open.
    patch_google(&rig, "a", json!({ "summary": "Something else" }));
    rig.sync().unwrap();
    let delete = EventSave { id: Some("a".into()), calendar: ME.into(), seen: shown.seen, ..EventSave::default() };
    rig.gate().delete_event(&delete).unwrap();
    push(&rig);
    assert!(writes(&rig).is_empty());
    assert_eq!(questions(&rig)[0].kind, QuestionKind::EventDeleteChanged);
}

fn refuse_new_rows(rig: &Rig) {
    let store = Store::existing(rig.google.dir()).unwrap().unwrap();
    store.conn.execute_batch("CREATE TRIGGER refuse BEFORE INSERT ON cal_queue BEGIN SELECT RAISE(ABORT, 'full'); END;").unwrap();
}

// 11
#[test]
fn a_deletion_and_creating_again_are_all_or_nothing() {
    let rig = rig_with(|r| vec![mine(r, "a", "Mine", 1), mine(r, "b", "Gone", 1)]);
    edit(&rig, "a", |f| f.title = "Edited".into());
    edit(&rig, "b", |f| f.title = "Edited too".into());
    rig.api().delete(ME, "b");
    let delete = opened(&rig, "a", EventScope::This);
    refuse_new_rows(&rig);
    assert!(rig.gate().delete_event(&delete).is_err());
    assert_eq!(queued(&rig), 2, "the edit is still there");
    let _ = rig.fetch_missing();
    let q = questions(&rig).remove(0);
    assert!(rig.gate().answer_event(q.id, &q.revision, &Answer::CreateAgain).is_err());
    assert_eq!(questions(&rig).len(), 1, "and so is the question");
}

// 14
#[test]
fn a_write_refused_for_quota_does_not_stop_reading() {
    let rig = rig_with(|r| vec![mine(r, "a", "Mine", 1)]);
    edit(&rig, "a", |f| f.title = "Edited".into());
    rig.put(ME, mine(&rig, "new", "Made at Google", 2));
    rig.api().write_faults.push(("PATCH", Fault::Reason(403, "quotaExceeded")));
    assert!(rig.sync().is_err());
    assert_eq!(rig.titles(), ["Edited", "Made at Google"]);
    assert_eq!(queued(&rig), 1);
}

// 18
#[test]
fn idle_connections_do_not_block_the_sign_in() {
    let mut rig = Rig::unconnected();
    std::sync::Arc::get_mut(&mut rig.google).unwrap().sign_in_limit = std::time::Duration::from_secs(20);
    let idle = std::sync::Mutex::new(Vec::new());
    let began = std::time::Instant::now();
    rig.google
        .connect(super::calendar_tests::CALENDAR, &|url| {
            let url_of = reqwest::Url::parse(url).unwrap();
            let back = url_of.query_pairs().find(|(k, _)| k == "redirect_uri").unwrap().1.into_owned();
            let port = reqwest::Url::parse(&back).unwrap().port().unwrap();
            for _ in 0..40 {
                idle.lock().unwrap().push(std::net::TcpStream::connect(("127.0.0.1", port)).unwrap());
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
            super::tests::browser(url)
        })
        .unwrap();
    assert!(began.elapsed() < std::time::Duration::from_secs(4), "{:?}", began.elapsed());
}

// 20
#[test]
fn an_unanswered_invitation_does_not_remind() {
    let rig = Rig::new();
    let invited = |id: &str, answer: &str| {
        let mut e = mine(&rig, id, id, 2);
        e["organizer"] = json!({ "email": "boss@example.com" });
        e["attendees"] = json!([{ "email": ME, "self": true, "responseStatus": answer }]);
        e["reminders"] = json!({ "useDefault": true });
        e
    };
    rig.put(ME, invited("open", "needsAction"));
    rig.put(ME, invited("maybe", "tentative"));
    rig.put(ME, invited("yes", "accepted"));
    let mut own = mine(&rig, "own", "own", 2);
    own["attendees"] = json!([{ "email": ME, "self": true, "responseStatus": "needsAction" }]);
    own["reminders"] = json!({ "useDefault": true });
    rig.put(ME, own);
    rig.sync().unwrap();
    let now = rig.google.now() as i64;
    let mut ids: Vec<String> =
        rig.store(|s, sub| calendar_view::upcoming(s, sub, now, &local_offset).unwrap()).into_iter().map(|e| e.id.2).collect();
    ids.sort();
    assert_eq!(ids, ["maybe", "own", "yes"]);
}

// 15
#[test]
fn a_calendar_change_is_sent_while_a_tasks_round_is_held_up() {
    let rig = Rig::unconnected();
    rig.google.connect(super::calendar_tests::BOTH, &super::tests::browser).unwrap();
    rig.put(ME, mine(&rig, "a", "Mine", 1));
    rig.sync().unwrap();
    edit(&rig, "a", |f| f.title = "Sent".into());
    rig.fake.hold(Some("/tasks/"));
    let asked = rig.fake.all().len();
    std::thread::scope(|scope| {
        let tasks = scope.spawn(|| rig.env(|env| rig.engine.sync(env)));
        // The Tasks round is now waiting for Google, holding its turn.
        while !rig.fake.all().iter().skip(asked).any(|s| s.path.starts_with("/tasks/")) {
            std::thread::yield_now();
        }
        rig.engine.request_calendar();
        super::commands::calendar_step(&rig.engine, &rig.google, &|| true);
        assert_eq!(at_google(&rig, "a")["summary"], "Sent");
        assert!(!tasks.is_finished(), "the Tasks round is still held up");
        rig.fake.hold(None);
        tasks.join().unwrap().unwrap();
    });
}

// 15: from the form to the request in a zone that is not this computer's.
#[test]
fn a_change_made_in_another_zone_arrives_as_the_right_instant() {
    // UTC+12:45, the Chatham Islands, all year here.
    let chatham = |_: i64| 12 * 3600 + 45 * 60;
    assert_ne!(chatham(0), local_offset(0));
    let rig = rig_with(|_| vec![]);
    let mut new = EventSave { zone: "Pacific/Chatham".into(), ..new_form(&rig, 1, "Far away") };
    let day = rig.day(3);
    (new.form.start_date, new.form.end_date) = (day.clone(), day.clone());
    (new.form.start_time, new.form.end_time) = ("09:00".into(), "10:00".into());
    rig.gate().save(&new, &chatham).unwrap();
    push(&rig);
    let body = writes(&rig).remove(0).body;
    let before = add_days(&day, -1);
    assert_eq!(body["start"], json!({ "dateTime": format!("{before}T20:15:00Z"), "timeZone": "Pacific/Chatham" }));
    assert_eq!(body["end"]["dateTime"], format!("{before}T21:15:00Z"));
    // Editing shows and sends it on that clock too.
    let id = body["id"].as_str().unwrap().to_string();
    let draft = rig.gate().draft(ME, &id, EventScope::This, &chatham).unwrap();
    assert_eq!((draft.form.start_date.as_str(), draft.form.start_time.as_str()), (day.as_str(), "09:00"));
    let mut save = EventSave { id: Some(id), calendar: ME.into(), seen: draft.seen, form: draft.form, zone: "Pacific/Chatham".into(), ..EventSave::default() };
    save.form.end_time = "11:30".into();
    rig.gate().save(&save, &chatham).unwrap();
    push(&rig);
    assert_eq!(writes(&rig).pop().unwrap().body["end"]["dateTime"], format!("{before}T22:45:00Z"));
}

// 17
#[test]
fn a_calendar_too_large_to_take_keeps_what_was_there() {
    let rig = rig_with(|r| vec![mine(r, "kept", "Kept", 1)]);
    for i in 0..20_001 {
        rig.put(ME, mine(&rig, &format!("e{i}"), "Many", 2));
    }
    rig.sync().unwrap();
    assert_eq!(rig.titles(), ["Kept"]);
    assert!(rig.status().calendar_error.is_some());
}

// 17
#[test]
fn an_answer_to_the_screen_is_capped_and_says_so() {
    let rig = Rig::new();
    for i in 0..2_100 {
        rig.put(ME, mine(&rig, &format!("e{i}"), "Many", 2));
    }
    rig.sync().unwrap();
    let (from, to) = (rig.day(0), rig.day(5));
    let list = rig.store(|s, sub| calendar_view::list(s, sub, &from, &to, &local_offset).unwrap());
    assert_eq!((list.events.len(), list.truncated), (2_000, true));
}

// 13
#[test]
fn hiding_a_calendar_with_unsent_changes_asks_what_to_do_with_them() {
    let rig = rig_with(|r| vec![mine(r, "a", "Mine", 1)]);
    edit(&rig, "a", |f| f.title = "Unsent".into());
    let ask = rig.gate().choose_calendars(&[TEAM.to_string()], None).unwrap();
    assert_eq!(ask, ["Ada"]);
    assert_eq!(rig.titles(), ["Unsent"], "nothing was done yet");
    assert!(rig.gate().choose_calendars(&[TEAM.to_string()], Some(true)).unwrap().is_empty());
    assert!(rig.titles().is_empty());
    push(&rig);
    assert_eq!(at_google(&rig, "a")["summary"], "Unsent");
    rig.gate().choose_calendars(&[ME.to_string()], None).unwrap();
    rig.sync().unwrap();
    edit(&rig, "a", |f| f.title = "Dropped".into());
    rig.gate().choose_calendars(&[], Some(false)).unwrap();
    assert_eq!(queued(&rig), 0);
}

// 17: the totals of a list, over its pages.
#[test]
fn a_list_over_its_total_limits_is_an_error_not_a_shorter_list() {
    let rig = rig_with(|r| vec![mine(r, "a", "One", 1), mine(r, "b", "Two", 1), mine(r, "c", "Three", 1)]);
    rig.api().page_size = 1;
    rig.tasks.lock().unwrap().page_size = 1;
    rig.tasks.lock().unwrap().lists.push(("L2".into(), "Second".into()));
    let gate = rig.gate();
    let send = |r| rig.google.authorized_while(&gate.sub, r, &|| true);
    let window = |limits| {
        calendar_api::Api { base: rig.google.endpoints().calendar.clone(), send: &send, retries: 0, limits }.window(ME, "2000-01-01T00:00:00Z", "2100-01-01T00:00:00Z")
    };
    assert_eq!(window(http::Limits::default()).unwrap().len(), 3);
    assert!(window(http::Limits { items: 2, bytes: 1 << 20 }).is_err());
    assert!(window(http::Limits { items: 100, bytes: 100 }).is_err());
    let lists = |limits| tasks_api::Api { base: rig.google.endpoints().tasks.clone(), send: &send, retries: 0, limits }.lists();
    assert_eq!(lists(http::Limits::default()).unwrap().len(), 2);
    assert!(lists(http::Limits { items: 1, bytes: 1 << 20 }).is_err());
    assert!(lists(http::Limits { items: 100, bytes: 20 }).is_err());
}

// 16: a description that was not all read can't be edited, however short it looks.
#[test]
fn a_description_that_was_cut_is_not_editable() {
    let rig = rig_with(|r| {
        let mut e = mine(r, "a", "Big", 1);
        e["description"] = format!("seen<script>{}</script>unseen", "x".repeat(300 * 1024)).into();
        vec![e]
    });
    assert!(rig.gate().draft(ME, "a", EventScope::This, &local_offset).unwrap().description_locked);
    let mut save = opened(&rig, "a", EventScope::This);
    save.form.description = "replaced".into();
    assert!(rig.gate().save(&save, &local_offset).is_err());
}

// 2: a yes for one thing is not a yes for another that was answered with no.
#[test]
fn a_later_yes_for_the_series_does_not_email_about_an_occurrence_answered_with_no() {
    let rig = Rig::new();
    rig.put(ME, with_guests(daily(&rig), &["bo@example.com"]));
    rig.sync().unwrap();
    edit_as(&rig, "r_1", EventScope::This, Some(false), |f| f.title = "Just this".into());
    edit_as(&rig, "r_2", EventScope::All, Some(true), |f| f.place = "Everywhere".into());
    push(&rig);
    let sent: Vec<(String, String)> = writes(&rig).iter().map(|w| (w.id.clone(), w.send_updates.clone())).collect();
    assert_eq!(sent, [("r_1".to_string(), "none".to_string()), ("r".to_string(), "all".to_string())]);
}

// 3: the copy of my own event on somebody else's calendar is a guest's copy: changing it would
// not change the event.
#[test]
fn my_event_as_it_appears_on_another_calendar_is_read_only() {
    let rig = Rig::new();
    const BOSS: &str = "boss@example.com";
    shared(&rig, BOSS, "writer");
    const OWN: &str = "own@group.calendar.google.com";
    shared(&rig, OWN, "owner");
    rig.put(BOSS, mine(&rig, "copy", "Mine, in the boss's calendar", 1));
    rig.put(OWN, mine(&rig, "copy2", "Mine, in my other calendar", 1));
    rig.sync().unwrap();
    for (calendar, id) in [(BOSS, "copy"), (OWN, "copy2")] {
        assert!(!rig.detail(calendar, id).unwrap().editable, "{calendar}");
        assert!(rig.gate().draft(calendar, id, EventScope::This, &local_offset).is_err());
    }
}

// 2: a no given when deleting one occurrence also holds for what waits for the series.
#[test]
fn a_no_given_when_deleting_is_not_outlived_by_an_earlier_yes_for_the_series() {
    let rig = Rig::new();
    rig.put(ME, with_guests(daily(&rig), &["bo@example.com"]));
    rig.sync().unwrap();
    edit_as(&rig, "r_1", EventScope::All, Some(true), |f| f.title = "Every".into());
    let mut save = opened(&rig, "r_2", EventScope::This);
    save.notify = Some(false);
    rig.gate().delete_event(&save).unwrap();
    push(&rig);
    assert!(writes(&rig).iter().all(|w| w.send_updates == "none"), "{:?}", writes(&rig));
}
