//! Changing events against the fake server: what is sent, and what never is.

use notedeck_types::add_days;
use notedeck_types::calendar::{EventForm, EventSave, EventScope};
use notedeck_types::google::{Answer, Question, QuestionKind};
use serde_json::{json, Value};

use super::calendar_tests::{Rig, ME, TEAM};
use super::calendar_view::{self, local_offset};
use super::fake::{calendar_entry, Fault};

/// A change at Google's API as it was asked for.
#[derive(Debug)]
pub(super) struct Write {
    pub(super) method: String,
    pub(super) id: String,
    pub(super) send_updates: String,
    pub(super) if_match: Option<String>,
    pub(super) body: Value,
}

pub(super) fn writes(rig: &Rig) -> Vec<Write> {
    rig.fake
        .all()
        .into_iter()
        .filter(|s| s.method != "GET" && s.path.starts_with("/calendar/"))
        .map(|s| Write {
            method: s.method.clone(),
            id: s.path.rsplit('/').next().unwrap().to_string(),
            send_updates: s.field("sendUpdates").unwrap_or("MISSING").to_string(),
            if_match: s.header("if-match").map(str::to_string),
            body: serde_json::from_slice(&s.body).unwrap_or_default(),
        })
        .collect()
}

pub(super) fn keys(v: &Value) -> Vec<&str> {
    v.as_object().map(|o| o.keys().map(String::as_str).collect()).unwrap_or_default()
}

/// An event the user organises.
pub(super) fn mine(rig: &Rig, id: &str, title: &str, n: i64) -> Value {
    let mut e = rig.timed(id, title, n);
    e["organizer"] = json!({ "email": ME });
    e["eventType"] = "default".into();
    e
}

pub(super) fn with_guests(mut e: Value, emails: &[&str]) -> Value {
    let mut list = vec![json!({ "email": ME, "self": true, "organizer": true, "responseStatus": "accepted" })];
    list.extend(emails.iter().map(|g| json!({ "email": g, "responseStatus": "needsAction" })));
    e["attendees"] = list.into();
    e
}

/// A rig that has read `events` of the primary calendar.
pub(super) fn rig_with(events: impl FnOnce(&Rig) -> Vec<Value>) -> Rig {
    let rig = Rig::new();
    for e in events(&rig) {
        rig.put(ME, e);
    }
    rig.sync().unwrap();
    rig
}

pub(super) fn new_form(rig: &Rig, n: i64, title: &str) -> EventSave {
    let draft = rig.gate().new_event(&rig.day(n), Some((600, 660)), &local_offset).unwrap();
    let mut form = draft.form;
    form.title = title.into();
    EventSave { form, zone: "Europe/Berlin".into(), ..EventSave::default() }
}

pub(super) fn create(rig: &Rig, n: i64, title: &str) -> String {
    rig.gate().save(&new_form(rig, n, title), &local_offset).unwrap();
    rig.store(|s, sub| s.ops(sub).unwrap().last().unwrap().event.clone())
}

/// Open the form of an event, and hand it back changed.
pub(super) fn opened(rig: &Rig, id: &str, scope: EventScope) -> EventSave {
    let draft = rig.gate().draft(ME, id, scope, &local_offset).unwrap();
    EventSave {
        id: Some(id.into()),
        calendar: ME.into(),
        scope,
        notify: draft.ask_guests.then_some(false),
        seen: draft.seen,
        form: draft.form,
        zone: "Europe/Berlin".into(),
    }
}

pub(super) fn edit(rig: &Rig, id: &str, change: impl FnOnce(&mut EventForm)) {
    edit_as(rig, id, EventScope::This, None, change);
}

pub(super) fn edit_as(rig: &Rig, id: &str, scope: EventScope, notify: Option<bool>, change: impl FnOnce(&mut EventForm)) {
    let mut save = opened(rig, id, scope);
    change(&mut save.form);
    save.notify = notify.or(save.notify);
    rig.gate().save(&save, &local_offset).unwrap();
}

pub(super) fn delete(rig: &Rig, id: &str, scope: EventScope) {
    let save = opened(rig, id, scope);
    rig.gate().delete_event(&save).unwrap();
}

pub(super) fn push(rig: &Rig) {
    rig.fetch_missing().unwrap();
}

pub(super) fn queued(rig: &Rig) -> usize {
    rig.store(|s, sub| s.ops(sub).unwrap().len())
}

pub(super) fn questions(rig: &Rig) -> Vec<Question> {
    rig.gate().event_questions(&local_offset).unwrap()
}

pub(super) fn answer(rig: &Rig, answer: Answer) {
    let q = questions(rig).remove(0);
    rig.gate().answer_event(q.id, &q.revision, &answer).unwrap();
}

pub(super) fn at_google(rig: &Rig, id: &str) -> Value {
    rig.api().get(ME, id).unwrap()
}

/// Google can be reached again.
pub(super) fn back(rig: &Rig) {
    rig.fake.route(|_| None);
}

#[test]
fn a_new_event_is_shown_waiting_sent_once_and_then_quiet() {
    let rig = rig_with(|_| vec![]);
    let id = create(&rig, 1, "  Dentist ");
    assert!(id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()));
    let shown = rig.shown(1, 1);
    assert_eq!((shown[0].title.as_str(), shown[0].waiting, shown[0].start_min), ("Dentist", true, 600));
    assert!(rig.detail(ME, &id).unwrap().editable);
    assert_eq!(rig.status().waiting, 1);
    assert!(writes(&rig).is_empty(), "a command never waits for Google");
    push(&rig);
    let sent = writes(&rig);
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].method.as_str(), sent[0].send_updates.as_str(), sent[0].if_match.clone()), ("POST", "none", None));
    assert_eq!(keys(&sent[0].body), ["end", "id", "start", "summary"]);
    assert_eq!(sent[0].body["start"]["timeZone"], "Europe/Berlin");
    let shown = rig.shown(1, 1);
    assert_eq!((shown.len(), shown[0].waiting, shown[0].start_min), (1, false, 600));
    assert_eq!((queued(&rig), rig.status().waiting), (0, 0));
    // A second round says nothing.
    rig.sync().unwrap();
    rig.sync().unwrap();
    assert_eq!(writes(&rig).len(), 1);
    assert_eq!(rig.shown(1, 1).len(), 1);
    // The calendar is remembered, the primary one by default.
    assert_eq!(new_form(&rig, 1, "").form.calendar, ME);
    let mut team = new_form(&rig, 2, "For the team");
    team.form.calendar = TEAM.into();
    rig.gate().save(&team, &local_offset).unwrap();
    assert_eq!(new_form(&rig, 1, "").form.calendar, TEAM);
}

#[test]
fn a_lost_reply_to_an_insert_makes_one_event() {
    let rig = rig_with(|_| vec![]);
    create(&rig, 1, "Once");
    rig.api().write_faults.push(("POST", Fault::LoseReply));
    assert!(rig.fetch_missing().is_err());
    assert_eq!((queued(&rig), rig.api().alive(ME).len()), (1, 1));
    push(&rig);
    assert_eq!((queued(&rig), rig.api().alive(ME).len(), writes(&rig).len()), (0, 1, 1));
    // And when it is only found by sending it again: 409, read it and go on.
    create(&rig, 2, "Twice");
    let twice = rig.store(|s, sub| s.ops(sub).unwrap()[0].event.clone());
    let id = twice.clone();
    let day = rig.timed("", "", 2);
    rig.api().before_write = Some(Box::new(move |c| {
        c.put(ME, json!({ "id": id, "summary": "Twice", "start": day["start"], "end": day["end"], "organizer": { "email": ME } }));
    }));
    push(&rig);
    assert_eq!((queued(&rig), rig.api().alive(ME).len()), (0, 2));
    assert!(questions(&rig).is_empty());
}

#[test]
fn offline_edits_fold_into_an_event_that_was_never_sent() {
    let rig = rig_with(|_| vec![]);
    let id = create(&rig, 1, "Draft");
    // Google can't be reached: nothing was tried.
    rig.fake.route(|_| Some(super::fake::Reply { status: 0, headers: Vec::new(), body: Vec::new() }));
    assert!(rig.fetch_missing().is_err());
    assert!(rig.status().calendar_error.is_some());
    edit(&rig, &id, |f| f.title = "Better".into());
    edit(&rig, &id, |f| f.place = "Room 1".into());
    assert_eq!((queued(&rig), rig.status().waiting), (1, 1));
    // Restarted, and online again.
    back(&rig);
    push(&rig);
    let sent = writes(&rig);
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].body["summary"].as_str(), sent[0].body["location"].as_str()), (Some("Better"), Some("Room 1")));
}

#[test]
fn deleting_an_event_that_was_never_sent_asks_google_nothing() {
    let rig = rig_with(|_| vec![]);
    let id = create(&rig, 1, "Never");
    delete(&rig, &id, EventScope::This);
    assert_eq!(queued(&rig), 0);
    assert!(rig.shown(0, 2).is_empty());
    push(&rig);
    assert!(writes(&rig).is_empty());
}

#[test]
fn changes_after_an_insert_that_may_have_arrived_are_kept() {
    let rig = rig_with(|_| vec![]);
    let id = create(&rig, 1, "First");
    rig.api().write_faults.push(("POST", Fault::LoseReply));
    assert!(rig.fetch_missing().is_err());
    edit(&rig, &id, |f| f.title = "Second".into());
    assert_eq!(queued(&rig), 2);
    push(&rig);
    assert_eq!(at_google(&rig, &id)["summary"], "Second");
    assert_eq!((queued(&rig), rig.api().alive(ME).len()), (0, 1));

    // Deleted after a lost reply: it is found and deleted.
    let id = create(&rig, 2, "Short lived");
    rig.api().write_faults.push(("POST", Fault::LoseReply));
    assert!(rig.fetch_missing().is_err());
    delete(&rig, &id, EventScope::This);
    assert!(rig.shown(2, 2).is_empty());
    push(&rig);
    assert_eq!((queued(&rig), rig.api().alive(ME).len()), (0, 1));
    // And one that never arrived is simply dropped.
    let id = create(&rig, 3, "Lost on the way");
    rig.api().write_faults.push(("POST", Fault::HangUp));
    assert!(rig.fetch_missing().is_err());
    delete(&rig, &id, EventScope::This);
    let before = writes(&rig).len();
    push(&rig);
    assert_eq!((queued(&rig), writes(&rig).len()), (0, before));
    assert!(questions(&rig).is_empty());
}

#[test]
fn an_edit_sends_only_what_changed_and_leaves_the_rest_alone() {
    let rig = rig_with(|r| {
        let mut e = with_guests(mine(r, "a", "Plan", 1), &["bo@example.com"]);
        e["description"] = "<p>Agenda <b>today</b></p>".into();
        e["conferenceData"] = json!({ "entryPoints": [{ "entryPointType": "video", "uri": "https://meet.google.com/x" }] });
        e["reminders"] = json!({ "useDefault": false, "overrides": [{ "method": "email", "minutes": 30 }] });
        e["colorId"] = "5".into();
        vec![e]
    });
    let draft = rig.gate().draft(ME, "a", EventScope::This, &local_offset).unwrap();
    assert!(draft.ask_guests && draft.formatted && !draft.description_locked);
    assert_eq!(draft.form.description, "Agenda today");
    let before = at_google(&rig, "a");
    // Saving it as it is sends nothing.
    edit_as(&rig, "a", EventScope::This, Some(true), |_| {});
    assert_eq!(queued(&rig), 0);
    edit_as(&rig, "a", EventScope::This, Some(true), |f| f.title = "New plan".into());
    push(&rig);
    let sent = writes(&rig);
    assert_eq!((sent[0].method.as_str(), sent[0].send_updates.as_str()), ("PATCH", "all"));
    assert_eq!(sent[0].if_match.as_deref(), before["etag"].as_str());
    assert_eq!(keys(&sent[0].body), ["summary"]);
    let after = at_google(&rig, "a");
    for kept in ["description", "attendees", "conferenceData", "reminders", "colorId", "start", "end"] {
        assert_eq!(after[kept], before[kept], "{kept}");
    }
    // Only a description the user edits is replaced, by plain text.
    edit_as(&rig, "a", EventScope::This, Some(false), |f| f.description = "Agenda tomorrow".into());
    push(&rig);
    let sent = writes(&rig);
    assert_eq!((keys(&sent[1].body), sent[1].send_updates.as_str()), (vec!["description"], "none"));
    assert_eq!(sent.len(), 2);
}

#[test]
fn guests_must_be_answered_and_new_ones_are_asked_about() {
    let rig = rig_with(|r| vec![with_guests(mine(r, "a", "Invite", 1), &["bo@example.com"]), mine(r, "solo", "Alone", 1)]);
    let mut save = opened(&rig, "a", EventScope::This);
    save.form.title = "Invitation".into();
    save.notify = None;
    assert!(rig.gate().save(&save, &local_offset).unwrap_err().contains("guests"));
    assert!(rig.gate().delete_event(&save).unwrap_err().contains("guests"));
    assert_eq!(queued(&rig), 0);
    // Without guests nobody is asked and nobody is emailed, whatever the caller says.
    edit_as(&rig, "solo", EventScope::This, Some(true), |f| f.title = "Still alone".into());
    push(&rig);
    assert_eq!(writes(&rig)[0].send_updates, "none");
    // Somebody is added at Google before the change is sent.
    edit_as(&rig, "solo", EventScope::This, None, |f| f.title = "Not alone".into());
    rig.api().change(ME, "solo", with_guests(json!({}), &["cy@example.com"]));
    push(&rig);
    assert_eq!(writes(&rig).len(), 1);
    assert_eq!(questions(&rig)[0].kind, QuestionKind::EventGuests);
    assert_eq!((rig.status().questions, rig.status().waiting), (1, 1));
    // It stays quiet, and the dialog stays good, until answered.
    let shown = questions(&rig)[0].revision.clone();
    rig.sync().unwrap();
    assert_eq!((writes(&rig).len(), questions(&rig)[0].revision.clone()), (1, shown));
    answer(&rig, Answer::Email(true));
    push(&rig);
    assert_eq!(writes(&rig)[1].send_updates, "all");
    assert_eq!(queued(&rig), 0);
    // Answered "no", then another guest appears: asked again, not sent silently.
    edit_as(&rig, "a", EventScope::This, Some(false), |f| f.title = "Invitation".into());
    rig.api().change(ME, "a", with_guests(json!({}), &["bo@example.com", "di@example.com"]));
    push(&rig);
    assert_eq!((writes(&rig).len(), questions(&rig)[0].kind), (2, QuestionKind::EventGuests));
    answer(&rig, Answer::LetGo);
    assert_eq!(queued(&rig), 0);
    // Deleting with guests carries the answer.
    rig.sync().unwrap();
    let mut save = opened(&rig, "a", EventScope::This);
    save.notify = Some(true);
    rig.gate().delete_event(&save).unwrap();
    push(&rig);
    let last = writes(&rig).pop().unwrap();
    assert_eq!((last.method.as_str(), last.send_updates.as_str()), ("DELETE", "all"));
    assert!(last.if_match.is_some());
}

#[test]
fn a_change_in_between_of_another_field_merges_and_of_the_same_one_asks() {
    let rig = rig_with(|r| vec![mine(r, "a", "Title", 1)]);
    // Another field changes between the read and the write: 412, read again, both stay.
    edit(&rig, "a", |f| f.title = "Mine".into());
    rig.api().before_write = Some(Box::new(|c| c.change(ME, "a", json!({ "location": "Theirs" }))));
    push(&rig);
    let e = at_google(&rig, "a");
    assert_eq!((e["summary"].as_str(), e["location"].as_str()), (Some("Mine"), Some("Theirs")));
    assert_eq!((writes(&rig).len(), queued(&rig)), (2, 0));
    // The same field: nothing is overwritten.
    rig.sync().unwrap();
    edit(&rig, "a", |f| f.title = "Mine again".into());
    rig.api().before_write = Some(Box::new(|c| c.change(ME, "a", json!({ "summary": "Their title" }))));
    push(&rig);
    assert_eq!(at_google(&rig, "a")["summary"], "Their title");
    let q = questions(&rig).remove(0);
    assert_eq!(q.kind, QuestionKind::EventConflict);
    assert!(q.id < 0);
    assert_eq!((q.fields[0].mine.as_str(), q.fields[0].google.as_str()), ("Mine again", "Their title"));
    let shown = rig.shown(1, 1);
    assert_eq!((shown[0].title.as_str(), shown[0].problem), ("Mine again", true));
    answer(&rig, Answer::UseNote);
    push(&rig);
    assert_eq!((at_google(&rig, "a")["summary"].as_str(), queued(&rig)), (Some("Mine again"), 0));
    // "Use Google" lets my change of that field go.
    rig.sync().unwrap();
    edit(&rig, "a", |f| {
        f.title = "Once more".into();
        f.place = "Here".into();
    });
    rig.api().change(ME, "a", json!({ "summary": "Theirs stays" }));
    push(&rig);
    let before = writes(&rig).len();
    answer(&rig, Answer::UseGoogle);
    push(&rig);
    let e = at_google(&rig, "a");
    assert_eq!((e["summary"].as_str(), e["location"].as_str()), (Some("Theirs stays"), Some("Here")));
    assert_eq!(keys(&writes(&rig)[before].body), ["location"]);
}

#[test]
fn an_old_answer_is_refused_and_a_new_value_at_google_is_asked_again() {
    let rig = rig_with(|r| vec![mine(r, "a", "Title", 1)]);
    edit(&rig, "a", |f| f.title = "Mine".into());
    rig.api().change(ME, "a", json!({ "summary": "Theirs" }));
    push(&rig);
    let old = questions(&rig).remove(0);
    rig.api().change(ME, "a", json!({ "summary": "Theirs, newer" }));
    rig.sync().unwrap();
    assert!(rig.gate().answer_event(old.id, &old.revision, &Answer::UseNote).unwrap_err().contains("changed"));
    // "Use my change" is about the value that was shown: another one is asked about.
    let q = questions(&rig).remove(0);
    rig.gate().answer_event(q.id, &q.revision, &Answer::UseNote).unwrap();
    rig.api().change(ME, "a", json!({ "summary": "Theirs, newest" }));
    push(&rig);
    assert!(writes(&rig).is_empty());
    assert_eq!(questions(&rig)[0].fields[0].google, "Theirs, newest");
}

#[test]
fn lost_replies_to_a_change_and_a_deletion_send_nothing_twice() {
    let rig = rig_with(|r| vec![with_guests(mine(r, "a", "Invite", 1), &["bo@example.com"])]);
    edit_as(&rig, "a", EventScope::This, Some(true), |f| f.title = "New".into());
    rig.api().write_faults.push(("PATCH", Fault::LoseReply));
    assert!(rig.fetch_missing().is_err());
    push(&rig);
    assert_eq!((writes(&rig).len(), queued(&rig)), (1, 0));
    rig.sync().unwrap();
    let mut save = opened(&rig, "a", EventScope::This);
    save.notify = Some(true);
    rig.gate().delete_event(&save).unwrap();
    rig.api().write_faults.push(("DELETE", Fault::LoseReply));
    assert!(rig.fetch_missing().is_err());
    push(&rig);
    assert_eq!((writes(&rig).len(), queued(&rig)), (2, 0));
    assert!(questions(&rig).is_empty() && rig.shown(1, 1).is_empty());
}

#[test]
fn deleting_an_event_that_changed_asks_again() {
    let rig = rig_with(|r| vec![mine(r, "a", "Old title", 1), mine(r, "b", "Other", 1)]);
    delete(&rig, "a", EventScope::This);
    delete(&rig, "b", EventScope::This);
    assert!(rig.shown(1, 1).is_empty());
    rig.api().change(ME, "a", json!({ "summary": "Important now" }));
    rig.api().change(ME, "b", json!({ "summary": "Other, changed" }));
    push(&rig);
    assert!(writes(&rig).is_empty());
    assert_eq!(questions(&rig).len(), 2);
    assert_eq!(questions(&rig)[0].kind, QuestionKind::EventDeleteChanged);
    // It is in sight again while it is asked about.
    assert_eq!(rig.shown(1, 1).len(), 2);
    answer(&rig, Answer::DeleteInGoogle);
    push(&rig);
    answer(&rig, Answer::UseGoogle);
    assert_eq!(queued(&rig), 0);
    assert_eq!(writes(&rig).len(), 1);
    assert_eq!(rig.api().alive(ME).len(), 1);
}

#[test]
fn an_event_deleted_in_google_with_a_waiting_change_is_let_go_or_made_again() {
    let rig = rig_with(|r| {
        let mut a = with_guests(mine(r, "a", "Gone soon", 1), &["bo@example.com"]);
        a["location"] = "Old room".into();
        vec![a, mine(r, "b", "Also gone", 2), mine(r, "c", "Deleted twice", 3)]
    });
    edit_as(&rig, "a", EventScope::This, Some(true), |f| f.title = "Renamed".into());
    edit(&rig, "b", |f| f.title = "Renamed too".into());
    delete(&rig, "c", EventScope::This);
    for id in ["a", "b", "c"] {
        rig.api().delete(ME, id);
    }
    rig.sync().unwrap();
    assert!(writes(&rig).is_empty());
    let asked = questions(&rig);
    assert_eq!(asked.iter().map(|q| q.kind).collect::<Vec<_>>(), [QuestionKind::EventDeleted; 2]);
    assert!(asked[0].can_create_again);
    answer(&rig, Answer::CreateAgain);
    push(&rig);
    let made = writes(&rig).remove(0);
    assert_eq!((made.method.as_str(), made.send_updates.as_str()), ("POST", "none"));
    assert_eq!((made.body["summary"].as_str(), made.body["location"].as_str()), (Some("Renamed"), Some("Old room")));
    assert!(made.body.get("attendees").is_none() && made.body["id"] != "a");
    answer(&rig, Answer::LetGo);
    assert_eq!((queued(&rig), rig.api().alive(ME).len()), (0, 1));
}

#[test]
fn read_only_events_are_never_written_even_by_a_direct_command() {
    let rig = Rig::new();
    let mut theirs = rig.timed("theirs", "Somebody's", 1);
    theirs["organizer"] = json!({ "email": "boss@example.com" });
    rig.put(ME, theirs);
    let mut birthday = mine(&rig, "bday", "Birthday", 1);
    birthday["eventType"] = "birthday".into();
    rig.put(ME, birthday);
    for (id, role) in [("reader", "reader"), ("private-writer", "writerWithoutPrivateAccess")] {
        let mut entry = calendar_entry(id, id, false, true);
        entry["accessRole"] = role.into();
        rig.api().list.push(entry);
        rig.put(id, mine(&rig, "x", "There", 1));
    }
    rig.sync().unwrap();
    // A form as the screen would have it, forged for each.
    let good = {
        rig.put(ME, mine(&rig, "ok", "Mine", 1));
        rig.sync().unwrap();
        opened(&rig, "ok", EventScope::This)
    };
    for (calendar, id) in [(ME, "theirs"), (ME, "bday"), ("reader", "x"), ("private-writer", "x")] {
        let d = rig.detail(calendar, id).unwrap();
        assert!(!d.editable && !d.read_only.is_empty(), "{id}");
        assert!(rig.gate().draft(calendar, id, EventScope::This, &local_offset).is_err());
        let mut forged = good.clone();
        (forged.calendar, forged.id) = (calendar.into(), Some(id.into()));
        forged.form.title = "Hacked".into();
        assert!(rig.gate().save(&forged, &local_offset).is_err(), "{id}");
        assert!(rig.gate().delete_event(&forged).is_err(), "{id}");
    }
    assert!(!rig.gate().new_event(&rig.day(1), None, &local_offset).unwrap().calendars.iter().any(|c| c.id == "reader"));
    let mut new = new_form(&rig, 1, "Nope");
    new.form.calendar = "reader".into();
    assert!(rig.gate().save(&new, &local_offset).is_err());
    assert_eq!(queued(&rig), 0);
    push(&rig);
    assert!(writes(&rig).is_empty());
    // Rights taken away after a change was queued: still nothing is written.
    edit(&rig, "ok", |f| f.title = "Too late".into());
    rig.api().change(ME, "ok", json!({ "organizer": { "email": "boss@example.com" } }));
    push(&rig);
    assert!(writes(&rig).is_empty());
    assert_eq!(questions(&rig)[0].kind, QuestionKind::EventFailed);
    answer(&rig, Answer::LetGo);
    assert_eq!(queued(&rig), 0);
}

#[test]
fn a_refusal_holds_one_event_and_an_account_wide_one_the_round() {
    let rig = rig_with(|r| vec![mine(r, "a", "One", 1), mine(r, "b", "Two", 2)]);
    edit(&rig, "a", |f| f.title = "One!".into());
    edit(&rig, "b", |f| f.title = "Two!".into());
    rig.api().write_faults.push(("PATCH", Fault::Reason(403, "forbiddenForNonOrganizer")));
    push(&rig);
    assert_eq!((at_google(&rig, "b")["summary"].as_str(), queued(&rig)), (Some("Two!"), 1));
    assert_eq!(questions(&rig)[0].kind, QuestionKind::EventFailed);
    assert!(!rig.detail(ME, "a").unwrap().problem.is_empty());
    // Not sent again by itself.
    let before = writes(&rig).len();
    rig.sync().unwrap();
    assert_eq!(writes(&rig).len(), before);
    answer(&rig, Answer::Retry);
    push(&rig);
    assert_eq!((at_google(&rig, "a")["summary"].as_str(), queued(&rig)), (Some("One!"), 0));
    rig.sync().unwrap();
    edit(&rig, "a", |f| f.title = "One?".into());
    edit(&rig, "b", |f| f.title = "Two?".into());
    rig.api().write_faults.push(("PATCH", Fault::Reason(403, "quotaExceeded")));
    let before = writes(&rig).len();
    assert!(rig.fetch_missing().is_err());
    assert_eq!((writes(&rig).len(), queued(&rig)), (before + 1, 2));
    assert!(questions(&rig).is_empty());
    push(&rig);
    assert_eq!(queued(&rig), 0);
    // Google's own trouble: kept, and the other event still goes.
    rig.sync().unwrap();
    edit(&rig, "a", |f| f.title = "One.".into());
    edit(&rig, "b", |f| f.title = "Two.".into());
    rig.api().write_faults.push(("PATCH", Fault::Status(500)));
    assert!(rig.fetch_missing().is_err());
    assert_eq!((queued(&rig), at_google(&rig, "b")["summary"].as_str()), (1, Some("Two.")));
    push(&rig);
    assert_eq!(queued(&rig), 0);
}

#[test]
fn the_queue_outlives_an_expired_token_and_a_restart_and_goes_with_a_disconnect() {
    let rig = rig_with(|r| vec![mine(r, "a", "Kept", 1)]);
    edit(&rig, "a", |f| f.title = "Still kept".into());
    rig.api().expired.insert(ME.into());
    rig.api().write_faults.push(("PATCH", Fault::Status(500)));
    assert!(rig.sync().is_err());
    assert_eq!(queued(&rig), 1);
    assert_eq!(rig.titles(), ["Still kept"]);
    // The stored queue is all there is to a restart.
    let again = super::engine::Engine::default();
    again.sync_calendar(&rig.google, false).unwrap();
    assert_eq!(at_google(&rig, "a")["summary"], "Still kept");
    edit(&rig, "a", |f| f.title = "Dropped".into());
    assert_eq!(rig.status().waiting, 1);
    // Disconnected while it is being sent: nothing more happens and nothing is left.
    let google = rig.google.clone();
    let (done, gone) = std::sync::mpsc::channel();
    rig.api().before_write = Some(Box::new(move |_| {
        let epoch = google.epoch();
        let other = google.clone();
        std::thread::spawn(move || done.send(other.disconnect().map(drop)));
        // The fake answers one request at a time, so the revoke only gets through after this.
        while google.epoch() == epoch {
            std::thread::yield_now();
        }
    }));
    let _ = rig.fetch_missing();
    gone.recv().unwrap().unwrap();
    assert!(super::store::Store::existing(rig.google.dir()).unwrap().is_none());
    assert_eq!(rig.status().waiting, 0);
}

pub(super) fn daily(rig: &Rig) -> Value {
    let mut m = mine(rig, "r", "Standup", 1);
    m["recurrence"] = json!(["RRULE:FREQ=DAILY;COUNT=4"]);
    m["start"]["timeZone"] = "Europe/Berlin".into();
    m["end"]["timeZone"] = "Europe/Berlin".into();
    m
}

#[test]
fn one_occurrence_and_the_whole_series() {
    let rig = rig_with(|r| vec![daily(r)]);
    assert!(rig.detail(ME, "r_1").unwrap().repeats);
    // One occurrence: everything.
    edit(&rig, "r_1", |f| {
        f.title = "Standup, late".into();
        f.start_time = "15:00".into();
        f.end_time = "16:00".into();
    });
    push(&rig);
    let sent = writes(&rig);
    assert_eq!((sent[0].id.as_str(), keys(&sent[0].body)), ("r_1", vec!["end", "start", "summary"]));
    assert_eq!(at_google(&rig, "r")["summary"], "Standup");
    rig.sync().unwrap();
    delete(&rig, "r_2", EventScope::This);
    push(&rig);
    let sent = writes(&rig);
    assert_eq!((sent[1].method.as_str(), sent[1].id.as_str(), &sent[1].body), ("PATCH", "r_2", &json!({ "status": "cancelled" })));
    rig.sync().unwrap();
    assert_eq!(rig.titles(), ["Standup", "Standup, late", "Standup"]);
    // All events: text only, on the series itself and with its etag.
    let mut save = opened(&rig, "r_0", EventScope::All);
    save.form.start_time = "07:00".into();
    assert!(rig.gate().save(&save, &local_offset).unwrap_err().contains("Google Calendar"));
    let etag = at_google(&rig, "r")["etag"].clone();
    edit_as(&rig, "r_0", EventScope::All, None, |f| f.title = "Daily".into());
    assert_eq!(rig.titles(), ["Daily", "Daily", "Daily"]);
    push(&rig);
    let sent = writes(&rig).pop().unwrap();
    assert_eq!((sent.id.as_str(), sent.if_match.as_deref(), keys(&sent.body)), ("r", etag.as_str(), vec!["summary"]));
    rig.sync().unwrap();
    // The changed occurrence keeps its own title, as at Google.
    assert_eq!(rig.titles(), ["Daily", "Standup, late", "Daily"]);
    delete(&rig, "r_0", EventScope::All);
    assert!(rig.titles().is_empty());
    push(&rig);
    let sent = writes(&rig).pop().unwrap();
    assert_eq!((sent.method.as_str(), sent.id.as_str(), sent.send_updates.as_str()), ("DELETE", "r", "none"));
    rig.sync().unwrap();
    assert!(rig.titles().is_empty() && questions(&rig).is_empty());
}

#[test]
fn a_series_changed_since_it_was_seen_asks_before_it_is_deleted() {
    let rig = rig_with(|r| vec![daily(r)]);
    delete(&rig, "r_1", EventScope::All);
    rig.api().change(ME, "r", json!({ "recurrence": ["RRULE:FREQ=DAILY;COUNT=9"] }));
    push(&rig);
    assert!(writes(&rig).is_empty());
    assert_eq!(questions(&rig)[0].kind, QuestionKind::EventDeleteChanged);
    answer(&rig, Answer::DeleteInGoogle);
    push(&rig);
    assert_eq!((writes(&rig).len(), queued(&rig)), (1, 0));
}

#[test]
fn a_whole_series_without_a_connection_is_compared_by_its_text() {
    let rig = rig_with(|r| vec![daily(r)]);
    rig.fake.route(|_| Some(super::fake::Reply { status: 0, headers: Vec::new(), body: Vec::new() }));
    edit_as(&rig, "r_1", EventScope::All, None, |f| f.title = "Offline".into());
    back(&rig);
    push(&rig);
    assert_eq!((at_google(&rig, "r")["summary"].as_str(), queued(&rig)), (Some("Offline"), 0));
}

#[test]
fn all_day_and_timed_switch_and_the_zone_stays() {
    let rig = rig_with(|r| {
        let mut a = mine(r, "a", "Trip", 1);
        a["start"]["timeZone"] = "Asia/Tokyo".into();
        a["end"]["timeZone"] = "Asia/Tokyo".into();
        vec![a]
    });
    edit(&rig, "a", |f| {
        f.all_day = true;
        f.end_date = add_days(&f.start_date, 1);
    });
    push(&rig);
    let day = rig.day(1);
    let body = writes(&rig).remove(0).body;
    assert_eq!(body["start"], json!({ "date": day, "dateTime": null, "timeZone": null }));
    // The last day is included in the form, and not at Google.
    assert_eq!(body["end"]["date"], add_days(&day, 2));
    assert!(at_google(&rig, "a")["start"].get("dateTime").is_none());
    rig.sync().unwrap();
    edit(&rig, "a", |f| f.all_day = false);
    push(&rig);
    let body = writes(&rig).pop().unwrap().body;
    assert!(body["start"]["date"].is_null() && body["start"]["dateTime"].as_str().unwrap().ends_with('Z'));
    assert_eq!(body["start"]["timeZone"], "Europe/Berlin");
    // A timed event keeps its own zone when its time changes.
    let rig = rig_with(|r| {
        let mut b = mine(r, "b", "Call", 1);
        b["start"]["timeZone"] = "Asia/Tokyo".into();
        b["end"]["timeZone"] = "Asia/Tokyo".into();
        vec![b]
    });
    let start = rig.shown(1, 1)[0].start_min;
    edit(&rig, "b", |f| f.end_time = "23:00".into());
    push(&rig);
    let body = writes(&rig).remove(0).body;
    assert_eq!((body["start"]["timeZone"].as_str(), body["end"]["timeZone"].as_str()), (Some("Asia/Tokyo"), Some("Asia/Tokyo")));
    assert_eq!((rig.shown(1, 1)[0].start_min, rig.shown(1, 1)[0].end_min), (start, 23 * 60));
}

#[test]
fn a_calendar_only_account_counts_and_answers_and_a_moved_event_shows_where_it_goes() {
    // `Rig::new` allows Calendar only.
    let rig = Rig::new();
    rig.put(ME, mine(&rig, "a", "Mine", 1));
    rig.sync().unwrap();
    // Moved far out of the days first looked at: it is there at once, and not where it was.
    edit(&rig, "a", |f| {
        f.start_date = add_days(&f.start_date, 40);
        f.end_date = add_days(&f.end_date, 40);
    });
    assert!(rig.shown(1, 1).is_empty());
    assert_eq!((rig.shown(41, 41).len(), rig.shown(41, 41)[0].waiting), (1, true));
    rig.api().change(ME, "a", json!({ "start": { "dateTime": "2030-01-01T10:00:00Z" }, "end": { "dateTime": "2030-01-01T11:00:00Z" } }));
    push(&rig);
    assert!(writes(&rig).is_empty());
    let status = rig.status();
    assert_eq!((status.waiting, status.questions), (1, 1));
    assert_eq!(questions(&rig)[0].fields[0].field, "Time");
    answer(&rig, Answer::UseGoogle);
    assert_eq!((queued(&rig), rig.status().questions), (0, 0));
}

#[test]
fn changes_of_one_series_keep_their_order_and_fold_only_the_latest() {
    let rig = rig_with(|r| vec![daily(r)]);
    edit(&rig, "r_1", |f| f.title = "One".into());
    edit(&rig, "r_1", |f| f.place = "Here".into());
    assert_eq!(queued(&rig), 1);
    edit_as(&rig, "r_1", EventScope::All, None, |f| f.title = "Every".into());
    edit(&rig, "r_1", |f| f.title = "After all".into());
    assert_eq!(queued(&rig), 3);
    push(&rig);
    // The occurrence is an exception by then, and keeps its own title when the series changes:
    // so the last change does not find what was seen, and asks.
    assert_eq!(questions(&rig)[0].fields[0].google, "One");
    answer(&rig, Answer::UseNote);
    push(&rig);
    let sent: Vec<String> = writes(&rig).iter().map(|w| w.id.clone()).collect();
    assert_eq!(sent, ["r_1", "r", "r_1"]);
    assert_eq!(at_google(&rig, "r_1")["summary"], "After all");
    assert_eq!(queued(&rig), 0);
}

#[test]
fn a_calendar_request_is_taken_only_by_the_process_that_syncs() {
    let engine = super::engine::Engine::default();
    let owned = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| engine.wait_calendar(|| owned.load(std::sync::atomic::Ordering::SeqCst)));
        engine.request_calendar();
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!waiting.is_finished(), "another process leaves it for the one that syncs");
        owned.store(true, std::sync::atomic::Ordering::SeqCst);
        engine.wake_up(); // as winning the lock does
        waiting.join().unwrap();
    });
    assert!(!engine.take_calendar_request());
}

#[test]
fn a_long_description_does_not_stop_other_changes_and_an_unknown_occurrence_is_not_called_deleted() {
    let rig = rig_with(|r| {
        let mut long = mine(r, "a", "Long", 1);
        long["description"] = "y".repeat(9000).into();
        vec![long, daily(r)]
    });
    assert!(rig.gate().draft(ME, "a", EventScope::This, &local_offset).unwrap().description_locked);
    let mut save = opened(&rig, "a", EventScope::This);
    save.form.description.push('!');
    assert!(rig.gate().save(&save, &local_offset).is_err());
    edit(&rig, "a", |f| f.title = "Longer".into());
    push(&rig);
    assert_eq!(keys(&writes(&rig)[0].body), ["summary"]);
    assert_eq!(at_google(&rig, "a")["description"].as_str().unwrap().len(), 9000);
    // The series is moved elsewhere before the deletion of one occurrence is sent.
    delete(&rig, "r_3", EventScope::This);
    rig.api().change(ME, "r", json!({ "recurrence": ["RRULE:FREQ=DAILY;COUNT=2"] }));
    push(&rig);
    assert_eq!(writes(&rig).len(), 1);
    assert_eq!(questions(&rig)[0].kind, QuestionKind::EventFailed);
}

#[test]
fn reminders_come_from_the_stored_events_with_what_waits() {
    let rig = Rig::new();
    let popup = |m: i64| json!({ "method": "popup", "minutes": m });
    let email = json!({ "method": "email", "minutes": 99 });
    rig.api().list[0]["defaultReminders"] = json!([popup(10), email]);
    rig.api().list[1]["defaultReminders"] = json!([popup(15)]);
    rig.api().list[1]["accessRole"] = "reader".into();
    let with = |mut e: Value, reminders: Value| {
        e["reminders"] = reminders;
        e
    };
    let default = json!({ "useDefault": true });
    rig.put(ME, with(mine(&rig, "default", "Default", 2), default.clone()));
    rig.put(ME, with(mine(&rig, "own", "Own", 3), json!({ "useDefault": false, "overrides": [popup(30), popup(5), email] })));
    rig.put(ME, with(mine(&rig, "none", "None", 3), json!({ "useDefault": false })));
    rig.put(ME, with(mine(&rig, "moved", "Moved", 4), default.clone()));
    rig.put(ME, with(mine(&rig, "deleted", "Deleted", 4), default.clone()));
    let mut declined = with(mine(&rig, "declined", "Declined", 2), default.clone());
    declined["attendees"] = json!([{ "email": ME, "self": true, "responseStatus": "declined" }]);
    rig.put(ME, declined);
    let mut private = with(rig.timed("busy", "Secret", 2), default.clone());
    private["visibility"] = "private".into();
    rig.put(TEAM, private);
    rig.put(TEAM, with(rig.timed("team", "Team", 2), default.clone()));
    rig.put(ME, with(rig.all_day("days", 5, 7), default));
    rig.sync().unwrap();

    let now = rig.google.now() as i64;
    let list = || rig.store(|s, sub| calendar_view::upcoming(s, sub, now, &local_offset).unwrap());
    let find = |id: &str| list().into_iter().find(|e| e.id.2 == id);
    let mut ids: Vec<String> = list().into_iter().map(|e| e.id.2).collect();
    ids.sort();
    assert_eq!(ids, ["days", "default", "deleted", "moved", "own", "team"]);
    assert_eq!(find("default").unwrap().minutes, [10]);
    assert_eq!(find("own").unwrap().minutes, [30, 5]);
    assert_eq!(find("team").unwrap().minutes, [15]);
    let days = find("days").unwrap();
    assert!(days.all_day && days.day == rig.day(5));
    assert_eq!(days.start, crate::reminders::midnight(&rig.day(5), &local_offset));
    assert_eq!(days.end, crate::reminders::midnight(&rig.day(7), &local_offset));

    // Changes that wait count: a new time, a deletion, and a new event with the defaults.
    let before = find("moved").unwrap().start;
    let mut change = opened(&rig, "moved", EventScope::This);
    change.form.start_date = rig.day(6);
    change.form.end_date = rig.day(6);
    rig.gate().save(&change, &local_offset).unwrap();
    rig.gate().delete_event(&opened(&rig, "deleted", EventScope::This)).unwrap();
    let new = create(&rig, 3, "Made here");
    assert!(find("moved").unwrap().start > before + 86_400);
    assert!(find("deleted").is_none());
    assert_eq!(find(&new).unwrap().minutes, [10]);

    // A calendar that is not shown any more reminds of nothing.
    rig.gate().local(|s| s.choose_calendars(&rig.gate().sub, &[ME.to_string()])).unwrap();
    assert!(find("team").is_none());
}
