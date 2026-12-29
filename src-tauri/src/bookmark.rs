//! Web bookmarks: the one request NoteDeck makes to a website, when the user asks for it.
//! It reads the page's title and description and nothing else.
//!
//! Notes can name any address, so the request is kept away from this computer and the local
//! network: every address a name has is checked, the connection goes to the checked address
//! (a second DNS answer is never asked for) and each redirect is checked again. The system
//! proxy is not used: it would look the name up itself, out of reach of these checks.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use notedeck_types::BookmarkInfo;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{header, Client, Url};

const TIMEOUT: Duration = Duration::from_secs(8);
const MAX_BODY: usize = 512 * 1024;
const MAX_REDIRECTS: usize = 5;
const MAX_URL: usize = 4096;
const MAX_TITLE: usize = 200;
const MAX_DESCRIPTION: usize = 500;

const NOT_PUBLIC: &str = "That address is on this computer or a private network, so NoteDeck does not contact it.";

type Lookup = dyn Fn(&str, u16) -> std::io::Result<Vec<SocketAddr>> + Send + Sync;

/// How names are looked up.
#[derive(Clone)]
struct Net {
    lookup: Arc<Lookup>,
    /// The fake server of a test: the one local address it may reach. Not in the app.
    #[cfg(test)]
    allow: Option<SocketAddr>,
}

impl Net {
    fn system() -> Self {
        Net {
            lookup: Arc::new(|host, port| Ok((host, port).to_socket_addrs()?.collect())),
            #[cfg(test)]
            allow: None,
        }
    }

    fn allowed(&self, _addr: SocketAddr) -> bool {
        #[cfg(test)]
        if self.allow == Some(_addr) {
            return true;
        }
        public(_addr.ip())
    }

    fn port_allowed(&self, port: u16) -> bool {
        #[cfg(test)]
        if self.allow.is_some_and(|a| a.port() == port) {
            return true;
        }
        matches!(port, 80 | 443)
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let special = matches!(a, 0 | 10 | 127)
        // Carrier-grade NAT.
        || (a == 100 && (64..128).contains(&b))
        // Link-local, with the cloud metadata addresses.
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 0 && matches!(c, 0 | 2))
        || (a == 192 && b == 31 && c == 196)
        || (a == 192 && b == 52 && c == 193)
        || (a == 192 && b == 88 && c == 99)
        || (a == 192 && b == 168)
        || (a == 192 && b == 175 && c == 48)
        || (a == 198 && matches!(b, 18 | 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        // Multicast, reserved and broadcast.
        || a >= 224;
    !special
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    // Only global unicast, 2000::/3. That leaves out unspecified, loopback, IPv4-mapped and
    // -compatible, NAT64 (64:ff9b::), discard, unique local, link-local and multicast.
    if s[0] & 0xe000 != 0x2000 {
        return false;
    }
    let special = (s[0] == 0x2001 && s[1] < 0x0200) // IETF protocols: Teredo, ORCHID, benchmarking
        || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
        || s[0] == 0x2002 // 6to4, which carries an IPv4 address
        || (s[0] == 0x2620 && s[1] == 0x004f && s[2] == 0x8000)
        || s[0] == 0x3ffe
        || (s[0] == 0x3fff && s[1] < 0x1000);
    !special
}

/// Whether an address is one of the public internet.
fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => public_v6(ip),
    }
}

/// An address as the user wrote it or a redirect gave it.
fn check_url(net: &Net, url: Url) -> Result<Url, String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Only web addresses (http and https) can be bookmarked.".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Addresses with a user name or password are not contacted.".into());
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("That is not a web address.".into());
    }
    if !url.port_or_known_default().is_some_and(|p| net.port_allowed(p)) {
        return Err("Only the usual web ports (80 and 443) are contacted.".into());
    }
    Ok(url)
}

/// Where to connect for `url`: all of its addresses, which must all be public.
async fn addresses(net: &Net, url: &Url) -> Result<Vec<SocketAddr>, String> {
    let port = url.port_or_known_default().unwrap_or(443);
    let host = url.host_str().unwrap_or_default();
    let literal = host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>().ok();
    let found = match literal {
        Some(ip) => vec![SocketAddr::new(ip, port)],
        None => {
            let (lookup, host) = (net.lookup.clone(), host.to_string());
            tauri::async_runtime::spawn_blocking(move || lookup(&host, port))
                .await
                .map_err(|_| "The name could not be looked up.".to_string())?
                .map_err(|_| "No website was found at that name.".to_string())?
        }
    };
    if found.is_empty() {
        return Err("No website was found at that name.".into());
    }
    if !found.iter().all(|a| net.allowed(*a)) {
        return Err(NOT_PUBLIC.into());
    }
    Ok(found)
}

/// Gives the checked addresses, whatever name is asked for.
struct Pinned(Vec<SocketAddr>);

impl Resolve for Pinned {
    fn resolve(&self, _: Name) -> Resolving {
        let found: Addrs = Box::new(self.0.clone().into_iter());
        Box::pin(std::future::ready(Ok(found)))
    }
}

/// A client for one hop: no proxy, no redirects of its own, no cookies, no Referer and no
/// decompression (so what is read is what was sent).
fn client(to: Vec<SocketAddr>) -> Result<Client, String> {
    // An error means a provider is already installed, which is as good.
    let _ = crate::google::http::provider().install_default();
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .http1_only()
        .user_agent("NoteDeck")
        .dns_resolver(Arc::new(Pinned(to)))
        .build()
        .map_err(|_| "A secure connection could not be set up.".to_string())
}

async fn request(net: &Net, address: &str) -> Result<BookmarkInfo, String> {
    let parsed = Url::parse(address).map_err(|_| "That is not a web address.".to_string())?;
    let mut url = check_url(net, parsed)?;
    for _ in 0..=MAX_REDIRECTS {
        let to = addresses(net, &url).await?;
        let mut response = client(to)?
            .get(url.clone())
            .header(header::ACCEPT, "text/html,application/xhtml+xml")
            .header(header::ACCEPT_ENCODING, "identity")
            .send()
            .await
            .map_err(|_| "The website could not be reached, or its certificate is not trusted.".to_string())?;
        let status = response.status().as_u16();
        let text = |name: header::HeaderName| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let next = text(header::LOCATION).and_then(|l| url.join(&l).ok()).ok_or("The website sent a redirect that leads nowhere.")?;
            if url.scheme() == "https" && next.scheme() != "https" {
                return Err("The website redirects to an unprotected (http) address.".into());
            }
            url = check_url(net, next).map_err(|e| format!("The website redirects to an address NoteDeck does not contact. {e}"))?;
            continue;
        }
        if !response.status().is_success() {
            return Err(format!("The website answered with an error ({status})."));
        }
        let kind = text(header::CONTENT_TYPE).unwrap_or_default();
        let mime = kind.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
        if !matches!(mime.as_str(), "text/html" | "application/xhtml+xml") {
            return Err("That address is not a web page.".into());
        }
        if text(header::CONTENT_ENCODING).is_some_and(|e| !e.trim().eq_ignore_ascii_case("identity")) {
            return Err("The website sent the page compressed although asked not to.".into());
        }
        let mut body = Vec::new();
        while body.len() < MAX_BODY {
            match response.chunk().await {
                Ok(Some(chunk)) => body.extend_from_slice(&chunk[..chunk.len().min(MAX_BODY - body.len())]),
                Ok(None) => break,
                Err(_) => return Err("The page could not be read to the end.".into()),
            }
        }
        return Ok(read_page(&body, &kind));
    }
    Err("The website redirects too many times.".into())
}

async fn timed(net: &Net, address: &str, limit: Duration) -> Result<BookmarkInfo, String> {
    if address.len() > MAX_URL {
        return Err("That address is too long.".into());
    }
    tokio::time::timeout(limit, request(net, address)).await.unwrap_or_else(|_| Err("The website took too long to answer.".into()))
}

// ------------------------------------------------------------------ the page

fn charset_of(value: &str) -> Option<&str> {
    let at = value.to_ascii_lowercase().find("charset=")?;
    let rest = value[at + 8..].trim_start_matches(['"', '\'']);
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || "-_.:+".contains(c))).unwrap_or(rest.len());
    Some(&rest[..end]).filter(|r| !r.is_empty())
}

fn decode(body: &[u8], content_type: &str) -> String {
    let head = String::from_utf8_lossy(&body[..body.len().min(4096)]).into_owned();
    let encoding = charset_of(content_type)
        .or_else(|| charset_of(&head))
        .and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    // A byte order mark wins.
    encoding.decode(body).0.into_owned()
}

fn entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = rest.bytes().take(32).position(|b| b == b';');
        let decoded = end.and_then(|end| {
            let name = &rest[1..end];
            let c = match name.strip_prefix('#') {
                Some(n) => {
                    let code = match n.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok(),
                        None => n.parse().ok(),
                    };
                    code.and_then(char::from_u32)
                }
                None => NAMED.iter().find(|(n, _)| *n == name).map(|(_, c)| *c),
            };
            c.map(|c| (c, end + 1))
        });
        match decoded {
            Some((c, used)) => {
                out.push(c);
                rest = &rest[used..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

const NAMED: [(&str, char); 30] = [
    ("amp", '&'), ("lt", '<'), ("gt", '>'), ("quot", '"'), ("apos", '\''), ("nbsp", ' '), ("hellip", '\u{2026}'),
    ("mdash", '\u{2014}'), ("ndash", '\u{2013}'), ("lsquo", '\u{2018}'), ("rsquo", '\u{2019}'), ("ldquo", '\u{201c}'),
    ("rdquo", '\u{201d}'), ("laquo", '\u{ab}'), ("raquo", '\u{bb}'), ("middot", '\u{b7}'), ("bull", '\u{2022}'),
    ("copy", '\u{a9}'), ("reg", '\u{ae}'), ("trade", '\u{2122}'), ("euro", '\u{20ac}'), ("pound", '\u{a3}'),
    ("eacute", '\u{e9}'), ("egrave", '\u{e8}'), ("agrave", '\u{e0}'), ("auml", '\u{e4}'), ("ouml", '\u{f6}'),
    ("uuml", '\u{fc}'), ("szlig", '\u{df}'), ("ccedil", '\u{e7}'),
];

/// One line of plain text: entities read, control and direction characters taken out.
fn clean(text: &str, max: usize) -> String {
    let kept: String = entities(text)
        .chars()
        .map(|c| if c.is_whitespace() || c.is_control() { ' ' } else { c })
        .filter(|c| !matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}'))
        .collect();
    let joined = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    match joined.char_indices().nth(max) {
        Some((at, _)) => format!("{}\u{2026}", joined[..at].trim_end()),
        None => joined,
    }
}

/// The attributes of a tag, from after its name to its `>`; returns the rest after it.
fn attributes(mut rest: &str) -> (Vec<(String, &str)>, &str) {
    let mut found = Vec::new();
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');
        if rest.is_empty() {
            return (found, rest);
        }
        if let Some(after) = rest.strip_prefix('>') {
            return (found, after);
        }
        let end = rest.find(|c: char| c.is_ascii_whitespace() || matches!(c, '=' | '>' | '/')).unwrap_or(rest.len()).max(1);
        let end = (end..=rest.len()).find(|&i| rest.is_char_boundary(i)).unwrap_or(rest.len());
        let name = rest[..end].to_ascii_lowercase();
        rest = rest[end..].trim_start();
        let Some(value) = rest.strip_prefix('=') else { continue };
        let value = value.trim_start();
        let (value, after) = match value.chars().next() {
            Some(q @ ('"' | '\'')) => match value[1..].find(q) {
                Some(end) => (&value[1..1 + end], &value[2 + end..]),
                None => return (found, ""),
            },
            _ => {
                let end = value.find(|c: char| c.is_ascii_whitespace() || c == '>').unwrap_or(value.len());
                value.split_at(end)
            }
        };
        rest = after;
        if found.len() < 32 {
            found.push((name, value));
        }
    }
}

/// `og:title` or `<title>`, and `og:description` or the description.
fn read_page(body: &[u8], content_type: &str) -> BookmarkInfo {
    let html = decode(body, content_type);
    // Lower-casing ASCII keeps every byte where it is.
    let lower = html.to_ascii_lowercase();
    let (mut title, mut og_title, mut description, mut og_description) = (None, None, None, None);
    let mut at = 0;
    while let Some(open) = lower[at..].find('<').map(|i| at + i) {
        let after = &lower[open + 1..];
        if after.starts_with("!--") {
            at = lower[open + 4..].find("-->").map_or(lower.len(), |i| open + 4 + i + 3);
            continue;
        }
        let name: String = after.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '/').take(16).collect();
        let start = open + 1 + name.len();
        match name.as_str() {
            // Text that is not HTML.
            "script" | "style" | "noscript" | "template" | "svg" => {
                let close = format!("</{name}");
                at = lower[start..].find(&close).map_or(lower.len(), |i| start + i + close.len());
            }
            "title" => {
                let (_, rest) = attributes(&html[start..]);
                let from = html.len() - rest.len();
                let end = lower[from..].find("</title").map_or(lower.len(), |i| from + i);
                title.get_or_insert_with(|| clean(&html[from..end], MAX_TITLE));
                at = end;
            }
            "meta" => {
                let (found, rest) = attributes(&html[start..]);
                let get = |key: &str| found.iter().find(|(n, _)| n == key).map(|(_, v)| *v);
                if let Some(content) = get("content") {
                    let what = get("property").or_else(|| get("name")).unwrap_or_default().to_ascii_lowercase();
                    match what.as_str() {
                        "og:title" => _ = og_title.get_or_insert_with(|| clean(content, MAX_TITLE)),
                        "og:description" => _ = og_description.get_or_insert_with(|| clean(content, MAX_DESCRIPTION)),
                        "description" => _ = description.get_or_insert_with(|| clean(content, MAX_DESCRIPTION)),
                        _ => {}
                    }
                }
                at = html.len() - rest.len();
            }
            "" => at = open + 1,
            _ => at = html.len() - attributes(&html[start..]).1.len(),
        }
    }
    let pick = |a: Option<String>, b: Option<String>| a.filter(|s| !s.is_empty()).or(b).unwrap_or_default();
    BookmarkInfo { title: pick(og_title, title), description: pick(og_description, description) }
}

// ------------------------------------------------------------------ the command

type Shared = Arc<tokio::sync::OnceCell<Result<BookmarkInfo, String>>>;

/// Requests under way: who asks for the same address meanwhile gets the same answer.
fn under_way() -> &'static Mutex<HashMap<String, Shared>> {
    static UNDER_WAY: OnceLock<Mutex<HashMap<String, Shared>>> = OnceLock::new();
    UNDER_WAY.get_or_init(Default::default)
}

async fn once(net: &Net, url: &str, limit: Duration) -> Result<BookmarkInfo, String> {
    let lock = || under_way().lock().unwrap_or_else(|e| e.into_inner());
    let cell = lock().entry(url.to_string()).or_default().clone();
    let answer = cell.get_or_init(|| timed(net, url, limit)).await.clone();
    let mut map = lock();
    if map.get(url).is_some_and(|c| Arc::ptr_eq(c, &cell)) {
        map.remove(url);
    }
    answer
}

/// The title and description a web page gives. Called only when the user asks for a bookmark.
#[tauri::command]
pub async fn fetch_bookmark(url: String) -> Result<BookmarkInfo, String> {
    once(&Net::system(), url.trim(), TIMEOUT).await
}

#[cfg(test)]
#[path = "bookmark_tests.rs"]
mod tests;
