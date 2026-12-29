//! Minimal browser contract. No filesystem paths, external scripts, CORS or
//! redirects to a host supplied by the browser.
use std::{
    io::{self, Write},
    ops::Range,
};

const FIELD: &str = "Cache-Control: private, no-store\r\nReferrer-Policy: same-origin\r\nX-Content-Type-Options: nosniff\r\nCross-Origin-Resource-Policy: same-origin\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'\r\nConnection: close\r\n";

#[derive(PartialEq, Eq)]
pub(super) enum Route {
    Landing,
    Claim,
    File,
}

pub(super) struct Request<'a> {
    pub route: Route,
    pub head: bool,
    pub range: Option<&'a str>,
    cookie: Option<&'a str>,
}

impl Request<'_> {
    pub fn has_cookie(&self, expected: &str) -> bool {
        self.cookie
            .is_some_and(|v| v.split(';').any(|s| s.trim() == expected))
    }
}

pub(super) fn parse<'a>(data: &'a [u8], host: &str, root: &str) -> Option<Request<'a>> {
    let mut headers = [httparse::EMPTY_HEADER; 48];
    let mut req = httparse::Request::new(&mut headers);
    if req.parse(data).ok()? != httparse::Status::Complete(data.len()) || req.version != Some(1) {
        return None;
    }
    let method = req.method?;
    let route = match (method, req.path?.strip_prefix(root)?) {
        ("GET" | "HEAD", "") => Route::Landing,
        ("POST", "/claim") => Route::Claim,
        ("GET" | "HEAD", "/file") => Route::File,
        _ => return None,
    };
    let (mut address, mut range, mut cookie, mut origin) = (None, None, None, None);
    for header in req.headers {
        let key = header.name;
        let slot = if key.eq_ignore_ascii_case("Host") {
            &mut address
        } else if key.eq_ignore_ascii_case("Range") {
            &mut range
        } else if key.eq_ignore_ascii_case("Cookie") {
            &mut cookie
        } else if key.eq_ignore_ascii_case("Origin") {
            &mut origin
        } else if key.eq_ignore_ascii_case("Transfer-Encoding")
            || (key.eq_ignore_ascii_case("Content-Length") && header.value != b"0")
            || (key.eq_ignore_ascii_case("Sec-Fetch-Site")
                && matches!(header.value, b"cross-site" | b"same-site")
                && route != Route::Landing)
        {
            return None;
        } else {
            continue;
        };
        if slot
            .replace(std::str::from_utf8(header.value).ok()?)
            .is_some()
        {
            return None;
        }
    }
    if address != Some(host)
        || origin.is_some_and(|value| value.strip_prefix("http://") != Some(host))
    {
        return None;
    }
    Some(Request {
        route,
        head: method == "HEAD",
        range,
        cookie,
    })
}

pub(super) fn range(value: Option<&str>, size: u64) -> Result<Range<u64>, ()> {
    let Some(value) = value else {
        return Ok(0..size);
    };
    let (first, last) = value
        .strip_prefix("bytes=")
        .and_then(|s| s.split_once('-'))
        .ok_or(())?;
    let number = |s: &str| {
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(());
        }
        s.parse::<u64>().map_err(|_| ())
    };
    let result = if first.is_empty() {
        size.saturating_sub(number(last)?)..size
    } else {
        number(first)?..if last.is_empty() {
            size
        } else {
            number(last)?.saturating_add(1).min(size)
        }
    };
    if result.is_empty() {
        Err(())
    } else {
        Ok(result)
    }
}

pub(super) fn deny(out: &mut impl Write) -> io::Result<()> {
    write!(
        out,
        "HTTP/1.1 404 Not Found\r\n{FIELD}Content-Length: 0\r\n\r\n"
    )
}

pub(super) fn redirect(out: &mut impl Write, root: &str, cookie: Option<&str>) -> io::Result<()> {
    write!(out, "HTTP/1.1 303 See Other\r\n{FIELD}Location: {root}\r\n")?;
    if let Some(cookie) = cookie {
        write!(
            out,
            "Set-Cookie: {cookie}; Path={root}; Max-Age=4000; HttpOnly; SameSite=Strict\r\n"
        )?;
    }
    write!(out, "Content-Length: 0\r\n\r\n")
}

pub(super) fn unsatisfiable(out: &mut impl Write, size: u64) -> io::Result<()> {
    write!(
        out,
        "HTTP/1.1 416 Range Not Satisfiable\r\n{FIELD}Content-Range: bytes */{size}\r\nContent-Length: 0\r\n\r\n"
    )
}

pub(super) fn headers(
    out: &mut impl Write,
    name: &str,
    size: u64,
    range: &Range<u64>,
    partial: bool,
) -> io::Result<()> {
    if partial {
        write!(
            out,
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{size}\r\n",
            range.start,
            range.end - 1
        )?;
    } else {
        write!(out, "HTTP/1.1 200 OK\r\n")?;
    }
    let mut encoded = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.".contains(&b) {
            encoded.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(encoded, "%{b:02X}");
        }
    }
    let fallback: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_. ".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    write!(
        out,
        "{FIELD}Accept-Ranges: bytes\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}\r\nContent-Length: {}\r\n\r\n",
        range.end - range.start
    )
}

pub(super) fn page(
    out: &mut impl Write,
    root: &str,
    english: bool,
    code: Option<&str>,
    approved: bool,
    head: bool,
) -> io::Result<()> {
    let (lang, request, compare, refresh_label, download, note, warning) = if english {
        (
            "en",
            "Request download",
            "Match this code on your PC, then approve the request.",
            "Refresh status",
            "Download",
            "Keep this page open until Safari finishes downloading. In the Files app, tap Browse and check Downloads or your chosen Safari download folder.",
            "Unencrypted local transfer. Use a trusted network only.",
        )
    } else {
        (
            "zh-CN",
            "请求下载",
            "请核对电脑上的数字，确认一致后在电脑上允许下载。",
            "刷新状态",
            "下载文件",
            "下载完成前请保留此页面。完成后打开「文件」App，点「浏览」，在「下载」或你为 Safari 设置的下载位置核对文件。",
            "局域网传输未加密，请仅在可信网络使用。",
        )
    };
    let (refresh, content) = match (approved, code) {
        (true, _) => (
            "",
            format!(r#"<a href="{root}/file" download>{download}</a><p>{note}</p>"#),
        ),
        (_, Some(code)) => (
            r#"<meta http-equiv="refresh" content="2">"#,
            format!(
                r#"<strong>{code}</strong><p>{compare}</p><a href="{root}">{refresh_label}</a>"#
            ),
        ),
        _ => (
            "",
            format!(
                r#"<form method="post" action="{root}/claim"><button>{request}</button></form>"#
            ),
        ),
    };
    let body = format!(
        r#"<!doctype html><html lang="{lang}"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">{refresh}<title>CopiaGo</title>
<style>:root{{color-scheme:light dark;font:17px/1.55 system-ui}}body{{margin:14vh auto;padding:24px;max-width:360px;text-align:center}}h1{{font-size:25px;letter-spacing:-1px;margin-bottom:40px}}button,a{{display:block;background:#1366ce;color:white;border:0;border-radius:14px;padding:15px;width:100%;box-sizing:border-box;font:inherit;text-decoration:none;font-weight:600}}strong{{font-size:38px;letter-spacing:6px;font-variant-numeric:tabular-nums}}small{{display:block;opacity:.75;margin-top:36px}}</style>
<main><h1>CopiaGo</h1>{content}<small>{warning}</small></main></html>"#
    );
    write!(
        out,
        "HTTP/1.1 200 OK\r\n{FIELD}Content-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )?;
    if !head {
        out.write_all(body.as_bytes())?;
    }
    Ok(())
}
