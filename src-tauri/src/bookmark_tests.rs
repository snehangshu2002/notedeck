//! The bookmark request against a fake server on this computer, which only tests may reach.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use super::*;

/// Answers each request with `answer(path)`, written as it is. Returns where it listens, the
/// requests seen and how many there were.
fn server(answer: impl Fn(&str) -> Vec<u8> + Send + 'static) -> (SocketAddr, Arc<Mutex<String>>, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (seen, count) = (Arc::new(Mutex::new(String::new())), Arc::new(AtomicUsize::new(0)));
    let (log, hits) = (seen.clone(), count.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut request = [0u8; 4096];
            let n = stream.read(&mut request).unwrap_or(0);
            let request = String::from_utf8_lossy(&request[..n]).into_owned();
            let path = request.split(' ').nth(1).unwrap_or("/").to_string();
            hits.fetch_add(1, Ordering::SeqCst);
            log.lock().unwrap().push_str(&request);
            let _ = stream.write_all(&answer(&path));
        }
    });
    (address, seen, count)
}

fn page(kind: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nSet-Cookie: a=b\r\nConnection: close\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body);
    out
}

fn moved(to: &str) -> Vec<u8> {
    format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
}

/// Names that lead to the fake server, and names that lead to places of their own.
fn net(server: SocketAddr) -> Net {
    Net {
        lookup: Arc::new(move |host, port| {
            let ip: IpAddr = match host {
                "site.test" => return Ok(vec![server]),
                "loop.test" => "127.0.0.1".parse().unwrap(),
                "lan.test" => "192.168.1.1".parse().unwrap(),
                "loop6.test" => "::1".parse().unwrap(),
                "both.test" => return Ok(vec![SocketAddr::new("93.184.216.34".parse().unwrap(), port), SocketAddr::new("10.0.0.1".parse().unwrap(), port)]),
                _ => return Err(std::io::ErrorKind::NotFound.into()),
            };
            Ok(vec![SocketAddr::new(ip, port)])
        }),
        allow: Some(server),
    }
}

fn get(net: &Net, url: &str) -> Result<BookmarkInfo, String> {
    tauri::async_runtime::block_on(timed(net, url, Duration::from_secs(5)))
}

#[test]
fn private_and_special_addresses_are_refused() {
    let refused = [
        "0.0.0.0", "0.1.2.3", "10.0.0.1", "10.255.255.255", "100.64.0.1", "100.100.100.200", "100.127.255.255", "127.0.0.1", "127.8.8.8",
        "169.254.169.254", "172.16.0.1", "172.31.255.255", "192.0.0.8", "192.0.2.1", "192.31.196.1", "192.52.193.1", "192.88.99.1",
        "192.168.0.1", "192.175.48.1", "198.18.0.1", "198.19.255.255", "198.51.100.7", "203.0.113.9", "224.0.0.1", "239.255.255.250",
        "240.0.0.1", "255.255.255.255",
        "::", "::1", "::ffff:127.0.0.1", "::ffff:8.8.8.8", "::127.0.0.1", "64:ff9b::808:808", "64:ff9b:1::1", "100::1", "fc00::1",
        "fd12:3456::1", "fe80::1", "fec0::1", "ff02::1", "2001::1", "2001:2::1", "2001:20::1", "2001:db8::1", "2002:7f00:1::1",
        "2620:4f:8000::1", "3ffe::1", "3fff::1", "5f00::1",
    ];
    for ip in refused {
        assert!(!public(ip.parse().unwrap()), "{ip}");
    }
    for ip in ["1.1.1.1", "8.8.8.8", "93.184.216.34", "100.63.255.255", "100.128.0.0", "172.15.0.1", "172.32.0.1", "192.0.3.1", "2606:2800:220:1::1", "2a00:1450:4001::1", "2001:4860:4860::8888"] {
        assert!(public(ip.parse().unwrap()), "{ip}");
    }
}

#[test]
fn addresses_are_checked_before_anything_is_sent() {
    // The rules of the app, with no way past them.
    let app = Net::system();
    for url in [
        "http://127.0.0.1/", "http://127.1/", "http://2130706433/", "http://0x7f.0.0.1/", "http://[::1]/", "http://[::ffff:7f00:1]/",
        "http://192.168.1.1/admin", "https://169.254.169.254/latest", "http://[fd00::1]/", "http://localhost/",
    ] {
        assert_eq!(get(&app, url), Err(NOT_PUBLIC.into()), "{url}");
    }
    for (url, why) in [
        ("file:///etc/passwd", "http and https"),
        ("ftp://example.com/", "http and https"),
        ("https://me:secret@example.com/", "user name"),
        ("https://me@example.com/", "user name"),
        ("http://example.com:8080/", "ports"),
        ("https://example.com:22/", "ports"),
        ("not an address", "not a web address"),
    ] {
        assert!(get(&app, url).unwrap_err().contains(why), "{url}");
    }
    let net = net("127.0.0.1:9".parse().unwrap());
    for url in ["http://loop.test/", "http://lan.test/", "http://loop6.test/", "http://both.test/"] {
        assert_eq!(get(&net, url), Err(NOT_PUBLIC.into()), "{url}");
    }
    assert!(get(&net, "http://nowhere.test/").unwrap_err().contains("No website"));
}

#[test]
fn a_page_gives_its_title_and_description_and_nothing_is_sent_with_the_request() {
    let (address, seen, _) = server(|path| match path {
        "/start" => moved("/page"),
        _ => page("text/html; charset=utf-8", b"<!doctype html><!-- <title>no</title> --><html><head><script>\"<title>no</title>\"</script><title> A &amp; B\n page </title><meta name=description content='Plain &lt;words&gt;'></head><body></body>"),
    });
    let url = format!("http://site.test:{}/start", address.port());
    let info = get(&net(address), &url).unwrap();
    assert_eq!(info, BookmarkInfo { title: "A & B page".into(), description: "Plain <words>".into() });
    let seen = seen.lock().unwrap().to_ascii_lowercase();
    assert!(seen.contains("user-agent: notedeck\r\n") && seen.contains("accept-encoding: identity"), "{seen}");
    for no in ["cookie:", "referer:", "authorization:"] {
        assert!(!seen.contains(no), "{seen}");
    }
}

#[test]
fn redirects_are_checked_and_counted() {
    let (address, _, count) = server(|path| match path {
        "/private" => moved("http://192.168.1.1/"),
        "/loopback" => moved("http://loop.test/"),
        "/file" => moved("file:///etc/passwd"),
        "/port" => moved("http://site.test:22/"),
        "/user" => moved("http://a:b@site.test/"),
        _ => moved("/again"),
    });
    let net = net(address);
    let at = |path: &str| get(&net, &format!("http://site.test:{}{path}", address.port())).unwrap_err();
    assert_eq!(at("/private"), NOT_PUBLIC);
    assert_eq!(at("/loopback"), NOT_PUBLIC);
    assert!(at("/file").contains("http and https"));
    assert!(at("/port").contains("ports"));
    assert!(at("/user").contains("user name"));
    let before = count.load(Ordering::SeqCst);
    assert!(at("/again").contains("too many"));
    assert_eq!(count.load(Ordering::SeqCst) - before, MAX_REDIRECTS + 1);
}

#[test]
fn what_is_no_page_or_too_much_is_not_taken() {
    let (address, _, _) = server(|path| match path {
        "/pdf" => page("application/pdf", b"%PDF"),
        "/none" => b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx".to_vec(),
        "/packed" => b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Encoding: gzip\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx".to_vec(),
        "/missing" => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        "/huge" => {
            let mut body = b"<title>Big</title>".to_vec();
            body.resize(MAX_BODY, b' ');
            body.extend_from_slice(b"<meta name=description content=late>");
            body.resize(MAX_BODY * 4, b' ');
            page("text/html", &body)
        }
        "/xhtml" => page("Application/XHTML+XML", b"<title>X</title>"),
        _ => Vec::new(),
    });
    let net = net(address);
    let at = |path: &str| get(&net, &format!("http://site.test:{}{path}", address.port()));
    assert!(at("/pdf").unwrap_err().contains("not a web page"));
    assert!(at("/none").unwrap_err().contains("not a web page"));
    assert!(at("/packed").unwrap_err().contains("compressed"));
    assert!(at("/missing").unwrap_err().contains("404"));
    assert_eq!(at("/huge").unwrap(), BookmarkInfo { title: "Big".into(), description: String::new() });
    assert_eq!(at("/xhtml").unwrap().title, "X");
    assert!(at("/nothing").is_err());
}

#[test]
fn a_slow_website_is_given_up() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            std::thread::spawn(move || {
                let _ = stream.read(&mut [0; 1024]);
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<title>");
                for _ in 0..100 {
                    std::thread::sleep(Duration::from_millis(100));
                    if stream.write_all(b"a").is_err() {
                        break;
                    }
                }
            });
        }
    });
    let started = Instant::now();
    let answer = tauri::async_runtime::block_on(timed(&net(address), &format!("http://site.test:{}/", address.port()), Duration::from_millis(600)));
    assert!(answer.unwrap_err().contains("too long"));
    assert!(started.elapsed() < Duration::from_secs(4));
}

#[test]
fn many_askers_make_one_request() {
    let (address, _, count) = server(|_| {
        std::thread::sleep(Duration::from_millis(200));
        page("text/html", b"<title>Once</title>")
    });
    let net = net(address);
    let url = format!("http://site.test:{}/one", address.port());
    tauri::async_runtime::block_on(async {
        let limit = Duration::from_secs(5);
        let (a, b) = tokio::join!(once(&net, &url, limit), once(&net, &url, limit));
        assert_eq!((a.unwrap().title, b.unwrap().title), ("Once".into(), "Once".into()));
    });
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[test]
fn odd_charsets_and_hostile_titles_become_plain_text() {
    let read = |body: &[u8], kind: &str| read_page(body, kind);
    assert_eq!(read(b"<title>Caf\xe9</title>", "text/html; charset=ISO-8859-1").title, "Caf\u{e9}");
    assert_eq!(read(b"<meta charset=\"windows-1251\"><title>\xcf\xf0\xe8</title>", "text/html").title, "\u{41f}\u{440}\u{438}");
    assert_eq!(read(b"<meta http-equiv=content-type content='text/html; charset=shift_jis'><title>\x82\xa0</title>", "text/html").title, "\u{3042}");
    let utf16: Vec<u8> = [0xff, 0xfe].into_iter().chain("<title>w</title>".encode_utf16().flat_map(u16::to_le_bytes)).collect();
    assert_eq!(read(&utf16, "text/html").title, "w");
    assert_eq!(read(b"<title>x\xff</title>", "text/html; charset=nonsense").title, "x\u{fffd}");

    let hostile = "<title>&lt;script&gt;alert(1)&lt;/script&gt;\r\n# Head [a](javascript:x)\u{202e}\u{2066}\u{0}&#x202e;&#0;</title>";
    assert_eq!(read(hostile.as_bytes(), "text/html").title, "<script>alert(1)</script> # Head [a](javascript:x)");
    let long = format!("<meta property=\"og:title\" content=\"{}\"><title>t</title>", "\u{e9}".repeat(900));
    assert_eq!(read(long.as_bytes(), "text/html").title.chars().count(), MAX_TITLE + 1);
    for broken in ["<title", "<meta content=\"", "<meta content=", "<a \u{e9}='x", "<!--", "&#99999999999;", "<title>a", "<<<>>>", "<meta =x content=y>"] {
        let _ = read(broken.as_bytes(), "text/html");
    }
    assert_eq!(read(b"<title>a", "text/html").title, "a");
}
