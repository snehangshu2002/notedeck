//! The calls of the Google Tasks API, typed. What to do with the answers is `tasks_sync`.

use serde::Deserialize;

use super::http::{ApiError, Limits, Body, Method, Request, Response};
use super::Error;

/// Google's own limits.
pub const MAX_TITLE: usize = 1024;
pub const MAX_NOTES: usize = 8192;
const PAGE: &str = "100";
/// Google allows 100,000 tasks in all, and deleted ones are listed too.
pub const LIMITS: Limits = Limits { items: 200_000, bytes: 128 * 1024 * 1024 };
/// A list with more pages than this is not believed.
const MAX_PAGES: usize = 1000;

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct GList {
    pub id: String,
    pub title: String,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct GTask {
    pub id: String,
    pub title: String,
    pub notes: String,
    /// `needsAction` or `completed`.
    pub status: String,
    /// A date; the time part is always zero and means nothing.
    pub due: String,
    /// RFC 3339, by Google's clock.
    pub updated: String,
    pub deleted: bool,
    pub position: String,
}

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Page<T> {
    items: Vec<T>,
    next_page_token: Option<String>,
}

impl<T> Default for Page<T> {
    fn default() -> Self {
        Page { items: Vec::new(), next_page_token: None }
    }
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
    fn url(&self, parts: &[&str]) -> Result<String, Error> {
        let bad = || Error::Api(ApiError::BadReply("an ID that can't be used"));
        let mut url = reqwest::Url::parse(&self.base).map_err(|_| bad())?;
        {
            let mut path = url.path_segments_mut().map_err(|()| bad())?;
            for part in parts {
                // These would be taken for steps in the path.
                if part.is_empty() || *part == "." || *part == ".." {
                    return Err(bad());
                }
                path.push(part);
            }
        }
        Ok(url.into())
    }

    fn call(&self, method: Method, parts: &[&str], body: Option<serde_json::Value>) -> Result<Response, Error> {
        let mut request = Request::new(method, self.url(parts)?);
        if let Some(body) = body {
            request.body = Body::Json(body);
        }
        request.retries = self.retries;
        (self.send)(request)
    }

    /// Every page, or an error: never a part of a list.
    fn pages<T: serde::de::DeserializeOwned>(&self, parts: &[&str], query: Vec<(&'static str, String)>) -> Result<Vec<T>, Error> {
        let url = self.url(parts)?;
        let mut all = Vec::new();
        let mut token: Option<String> = None;
        let mut bytes = 0usize;
        for _ in 0..MAX_PAGES {
            let mut request = Request::new(Method::GET, url.clone());
            request.query = query.clone();
            if let Some(token) = &token {
                request.query.push(("pageToken", token.clone()));
            }
            request.retries = self.retries;
            let response = (self.send)(request)?;
            bytes += response.body.len();
            let page: Page<T> = response.json()?;
            all.extend(page.items);
            if all.len() > self.limits.items || bytes > self.limits.bytes {
                return Err(Error::Api(ApiError::BadReply("too much to take")));
            }
            token = page.next_page_token.filter(|t| !t.is_empty());
            if token.is_none() {
                return Ok(all);
            }
        }
        Err(Error::Api(ApiError::BadReply("the list does not end")))
    }

    pub fn lists(&self) -> Result<Vec<GList>, Error> {
        self.pages(&["users", "@me", "lists"], vec![("maxResults", PAGE.into())])
    }

    pub fn tasks(&self, list: &str, updated_min: Option<&str>) -> Result<Vec<GTask>, Error> {
        let mut query = vec![
            ("maxResults", PAGE.to_string()),
            // Always said: the defaults differ, and a task left out would look like one that is gone.
            ("showCompleted", "true".into()),
            ("showHidden", "true".into()),
            ("showDeleted", "true".into()),
        ];
        if let Some(min) = updated_min {
            query.push(("updatedMin", min.to_string()));
        }
        self.pages(&["lists", list, "tasks"], query)
    }

    fn task(response: Response) -> Result<GTask, Error> {
        let task: GTask = response.json()?;
        if task.id.is_empty() {
            return Err(Error::Api(ApiError::BadReply("a task without an ID")));
        }
        Ok(task)
    }

    pub fn get(&self, list: &str, id: &str) -> Result<GTask, Error> {
        Self::task(self.call(Method::GET, &["lists", list, "tasks", id], None)?)
    }

    pub fn insert(&self, list: &str, body: serde_json::Value) -> Result<GTask, Error> {
        Self::task(self.call(Method::POST, &["lists", list, "tasks"], Some(body))?)
    }

    pub fn patch(&self, list: &str, id: &str, body: serde_json::Value) -> Result<GTask, Error> {
        Self::task(self.call(Method::PATCH, &["lists", list, "tasks", id], Some(body))?)
    }

    pub fn delete(&self, list: &str, id: &str) -> Result<(), Error> {
        self.call(Method::DELETE, &["lists", list, "tasks", id], None).map(|_| ())
    }
}
