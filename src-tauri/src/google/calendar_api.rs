//! The calls of the Google Calendar API, typed. What to do with the answers is
//! `calendar_sync` (reading) and `cal_write` (changing).
//!
//! Every write says `sendUpdates` (`all` or `none`), and a change or deletion carries
//! `If-Match`. No write is repeated after a server error: only a rate limit, on which Google
//! did nothing, is retried. `conferenceDataVersion` is left at 0, so conference data in a
//! request is ignored and the event keeps what it has.

use serde::{Deserialize, Serialize};

use super::http::{ApiError, Limits, Body, Method, Request, Response};
use super::Error;

/// A list with more pages than this is not believed.
const MAX_PAGES: usize = 1000;
/// Events per page of a window. Full events can be large and a reply is limited to 8 MiB
/// (`http::MAX_RESPONSE`), so a page that is still too large is asked for again in smaller ones.
const WINDOW_PAGES: [&str; 3] = ["500", "100", "20"];
/// The change feed only gives IDs and nothing of it is kept, and without a token it goes
/// through every event of the calendar: it may be much longer than the other lists.
const FEED_LIMITS: Limits = Limits { items: 1_000_000, bytes: 64 * 1024 * 1024 };
/// Of an event with more guests, Google sends only the signed-in user.
const MAX_ATTENDEES: &str = "100";
/// The change feed is only asked whether something changed. A token belongs to its query, so
/// these two are sent with every call of its life, and must not change without dropping the
/// stored tokens.
const FEED: [(&str, &str); 3] =
    [("maxResults", "2500"), ("singleEvents", "false"), ("fields", "nextPageToken,nextSyncToken,items(id)")];

/// What NoteDeck keeps of an event.
macro_rules! event_fields {
    () => {
        "id,etag,status,summary,description,location,colorId,visibility,recurringEventId,originalStartTime,start,end,\
         organizer(self,email),creator(self),attendees(email,displayName,self,responseStatus,organizer,resource),attendeesOmitted,\
         eventType,htmlLink,hangoutLink,conferenceData(entryPoints(entryPointType,uri)),reminders,\
         guestsCanModify,guestsCanInviteOthers,guestsCanSeeOtherGuests,updated,recurrence"
    };
}
const WINDOW_FIELDS: &str = concat!("nextPageToken,items(", event_fields!(), ")");

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct GReminder {
    pub method: String,
    pub minutes: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GReminders {
    pub use_default: bool,
    pub overrides: Vec<GReminder>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GCalendar {
    pub id: String,
    pub summary: String,
    pub summary_override: String,
    pub background_color: String,
    pub foreground_color: String,
    /// `freeBusyReader`, `reader`, `writerWithoutPrivateAccess`, `writer` or `owner`.
    pub access_role: String,
    pub primary: bool,
    pub selected: bool,
    pub deleted: bool,
    pub time_zone: String,
    pub default_reminders: Vec<GReminder>,
}

/// `date` for an all-day event, `dateTime` (RFC 3339) otherwise.
#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GTime {
    pub date: String,
    pub date_time: String,
    pub time_zone: String,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GPerson {
    #[serde(rename = "self")]
    pub is_self: bool,
    pub email: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GAttendee {
    pub email: String,
    pub display_name: String,
    #[serde(rename = "self")]
    pub is_self: bool,
    /// `needsAction`, `declined`, `tentative` or `accepted`.
    pub response_status: String,
    pub organizer: bool,
    pub resource: bool,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GEntryPoint {
    pub entry_point_type: String,
    pub uri: String,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GConference {
    pub entry_points: Vec<GEntryPoint>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GEvent {
    pub id: String,
    pub etag: String,
    /// `confirmed`, `tentative` or `cancelled`.
    pub status: String,
    pub summary: String,
    pub description: String,
    pub location: String,
    pub color_id: String,
    pub visibility: String,
    pub recurring_event_id: String,
    pub original_start_time: GTime,
    pub start: GTime,
    pub end: GTime,
    pub organizer: GPerson,
    pub creator: GPerson,
    pub attendees: Vec<GAttendee>,
    pub attendees_omitted: bool,
    pub event_type: String,
    pub html_link: String,
    pub hangout_link: String,
    pub conference_data: GConference,
    pub reminders: GReminders,
    pub guests_can_modify: Option<bool>,
    pub guests_can_invite_others: Option<bool>,
    pub guests_can_see_other_guests: Option<bool>,
    pub updated: String,
    /// Only a repeating event itself has it.
    pub recurrence: Vec<String>,
}

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Page<T> {
    items: Vec<T>,
    next_page_token: Option<String>,
    next_sync_token: Option<String>,
}

impl<T> Default for Page<T> {
    fn default() -> Self {
        Page { items: Vec::new(), next_page_token: None, next_sync_token: None }
    }
}

#[derive(Deserialize)]
struct Id {}

/// What the change feed said.
#[derive(Debug, PartialEq)]
pub struct Feed {
    /// Something changed since the token given (never set without one).
    pub changed: bool,
    pub token: String,
}

pub struct Api<'a> {
    pub base: String,
    /// Sends a request as the signed-in account.
    pub send: &'a dyn Fn(Request) -> Result<Response, Error>,
    /// How often a request is repeated when Google asks to slow down.
    pub retries: u32,
    pub limits: Limits,
}

impl Api<'_> {
    /// The path is built segment by segment: calendar IDs hold `@` and `#`.
    fn url(&self, parts: &[&str]) -> Result<String, Error> {
        let bad = || Error::Api(ApiError::BadReply("an ID that can't be used"));
        let mut url = reqwest::Url::parse(&self.base).map_err(|_| bad())?;
        {
            let mut path = url.path_segments_mut().map_err(|()| bad())?;
            for part in parts {
                if part.is_empty() || *part == "." || *part == ".." {
                    return Err(bad());
                }
                path.push(part);
            }
        }
        Ok(url.into())
    }

    fn get_url(&self, url: &str, query: Vec<(&'static str, String)>) -> Result<Response, Error> {
        let mut request = Request::new(Method::GET, url);
        request.query = query;
        request.retries = self.retries;
        (self.send)(request)
    }

    /// Every page, or an error: never a part of a list. Returns the last page's sync token.
    fn pages<T: serde::de::DeserializeOwned>(
        &self,
        parts: &[&str],
        query: &[(&'static str, String)],
        limits: Limits,
    ) -> Result<(Vec<T>, String), Error> {
        let url = self.url(parts)?;
        let mut all = Vec::new();
        let mut bytes = 0usize;
        let mut token: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut query = query.to_vec();
            if let Some(token) = &token {
                query.push(("pageToken", token.clone()));
            }
            // A page can be short, or empty, and still have a next one.
            let response = self.get_url(&url, query)?;
            bytes += response.body.len();
            let page: Page<T> = response.json()?;
            all.extend(page.items);
            if all.len() > limits.items || bytes > limits.bytes {
                return Err(Error::Api(ApiError::BadReply("too much to take")));
            }
            token = page.next_page_token.filter(|t| !t.is_empty());
            if token.is_none() {
                return Ok((all, page.next_sync_token.unwrap_or_default()));
            }
        }
        Err(Error::Api(ApiError::BadReply("the list does not end")))
    }

    pub fn calendars(&self) -> Result<Vec<GCalendar>, Error> {
        Ok(self.pages(&["users", "me", "calendarList"], &[("maxResults", "250".to_string())], self.limits)?.0)
    }

    /// The changes of a calendar since `token`; without one, only a token to start from.
    /// An expired token is `ApiError::Gone`.
    pub fn feed(&self, calendar: &str, token: Option<&str>) -> Result<Feed, Error> {
        let mut query: Vec<(&'static str, String)> = FEED.iter().map(|(k, v)| (*k, v.to_string())).collect();
        if let Some(token) = token {
            query.push(("syncToken", token.to_string()));
        }
        let (items, next) = self.pages::<Id>(&["calendars", calendar, "events"], &query, FEED_LIMITS)?;
        if next.is_empty() {
            return Err(Error::Api(ApiError::BadReply("no sync token")));
        }
        Ok(Feed { changed: token.is_some() && !items.is_empty(), token: next })
    }

    /// Every event that ends after `min` and starts before `max` (RFC 3339), repeating ones
    /// as their single occurrences.
    pub fn window(&self, calendar: &str, min: &str, max: &str) -> Result<Vec<GEvent>, Error> {
        let mut sizes = WINDOW_PAGES.iter().peekable();
        while let Some(size) = sizes.next() {
            let query = [
                ("maxResults", size.to_string()),
                ("singleEvents", "true".into()),
                ("showDeleted", "false".into()),
                ("timeMin", min.to_string()),
                ("timeMax", max.to_string()),
                ("maxAttendees", MAX_ATTENDEES.into()),
                ("fields", WINDOW_FIELDS.into()),
            ];
            match self.pages(&["calendars", calendar, "events"], &query, self.limits) {
                Err(Error::Api(ApiError::BadReply("too large"))) if sizes.peek().is_some() => {}
                other => return Ok(other?.0),
            }
        }
        Err(Error::Api(ApiError::BadReply("too large")))
    }

    /// One event by itself (a cancelled one too).
    pub fn event(&self, calendar: &str, id: &str) -> Result<GEvent, Error> {
        let url = self.url(&["calendars", calendar, "events", id])?;
        let query = vec![("fields", event_fields!().to_string()), ("maxAttendees", MAX_ATTENDEES.into())];
        let event: GEvent = self.get_url(&url, query)?.json()?;
        if event.id.is_empty() {
            return Err(Error::Api(ApiError::BadReply("an event without an ID")));
        }
        Ok(event)
    }

    fn write(&self, method: Method, url: String, etag: Option<&str>, body: Option<&serde_json::Value>, email: bool) -> Result<Response, Error> {
        let mut request = Request::new(method, url);
        request.query = vec![("sendUpdates", if email { "all" } else { "none" }.to_string())];
        if let Some(body) = body {
            request.query.push(("fields", event_fields!().to_string()));
            request.query.push(("maxAttendees", MAX_ATTENDEES.into()));
            request.body = Body::Json(body.clone());
        }
        if let Some(etag) = etag {
            request.headers.push(("If-Match", etag.to_string()));
        }
        request.idempotent = false;
        request.retries = self.retries;
        (self.send)(request)
    }

    fn written(response: Response) -> Result<GEvent, Error> {
        let event: GEvent = response.json()?;
        if event.id.is_empty() {
            return Err(Error::Api(ApiError::BadReply("an event without an ID")));
        }
        Ok(event)
    }

    /// `body` holds the ID, chosen by NoteDeck: sent twice, the second time is `Conflict`.
    /// A new event has no guests, so nobody is ever emailed.
    pub fn insert(&self, calendar: &str, body: &serde_json::Value) -> Result<GEvent, Error> {
        let url = self.url(&["calendars", calendar, "events"])?;
        Self::written(self.write(Method::POST, url, None, Some(body), false)?)
    }

    pub fn patch(&self, calendar: &str, id: &str, etag: &str, body: &serde_json::Value, email: bool) -> Result<GEvent, Error> {
        let url = self.url(&["calendars", calendar, "events", id])?;
        Self::written(self.write(Method::PATCH, url, Some(etag), Some(body), email)?)
    }

    pub fn delete(&self, calendar: &str, id: &str, etag: &str, email: bool) -> Result<(), Error> {
        let url = self.url(&["calendars", calendar, "events", id])?;
        self.write(Method::DELETE, url, Some(etag), None, email).map(|_| ())
    }
}
