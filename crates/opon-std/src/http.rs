//! `std.urlGet`: a plain HTTP/1.1 client.

use crate::host::{bool_option, host, text_value};
use crate::url::Url;
use opon_vm::shape::attr;
use opon_vm::{Args, Result, Runtime, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);

struct Response {
    status: i32,
    /// Lines as they came, each with its end.
    headers: Vec<u8>,
    body: Vec<u8>,
}

pub fn url_get(rt: &mut Runtime, args: &Args) -> Result {
    let text = rt.to_string(args.get(0))?.to_rust_string();
    let options = args.get(1);
    let binary = bool_option(rt, options, "binary", false)?;
    let full = bool_option(rt, options, "full", false)?;
    // As curl: a name alone is one of a web server.
    let url = Url::parse(&text, None)
        .filter(|u| u.host.is_some())
        .or_else(|| Url::parse(&format!("http://{text}"), None));
    let Some(url) = url else {
        return rt.throw_type(&format!("Invalid URL: {text}"));
    };
    match &*url.scheme {
        "http" => {}
        "https" => {
            return rt.throw_type("urlGet does not support https: this build of opon has no TLS");
        }
        scheme => return rt.throw_type(&format!("urlGet does not support the scheme '{scheme}'")),
    }
    host(rt).stdout.borrow_mut().flush();
    // A server that cannot be reached is no exception, as in quickjs-ng.
    let response = get(&url).ok();
    let is_ok = response
        .as_ref()
        .is_some_and(|r| (200..300).contains(&r.status));
    let body = match &response {
        Some(r) if full || is_ok => {
            if binary {
                rt.new_array_buffer(&r.body)?.into()
            } else {
                text_value(rt, &r.body)
            }
        }
        _ => Value::NULL,
    };
    if !full {
        return Ok(body);
    }
    let result = rt.new_object();
    rt.define_builtin(result, "response", body, attr::ALL);
    if let Some(response) = response {
        let headers = text_value(rt, &response.headers);
        rt.define_builtin(result, "responseHeaders", headers, attr::ALL);
        rt.define_builtin(result, "status", response.status.into(), attr::ALL);
    }
    Ok(result.into())
}

fn connect(url: &Url) -> std::io::Result<TcpStream> {
    let name = url.host.as_deref().unwrap_or("");
    let name = name.trim_start_matches('[').trim_end_matches(']');
    let mut last = std::io::Error::other("the host has no address");
    for address in (name, url.port.unwrap_or(80)).to_socket_addrs()? {
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
            Ok(stream) => return Ok(stream),
            Err(error) => last = error,
        }
    }
    Err(last)
}

fn get(url: &Url) -> std::io::Result<Response> {
    let mut stream = connect(url)?;
    let query = url
        .query
        .as_ref()
        .map_or(String::new(), |q| format!("?{q}"));
    let mut request = format!(
        "GET {}{query} HTTP/1.1\r\nHost: {}\r\nUser-Agent: opon/{}\r\nAccept: */*\r\nConnection: close\r\n",
        url.path_text(),
        url.host_text(),
        env!("CARGO_PKG_VERSION"),
    );
    if !url.username.is_empty() || !url.password.is_empty() {
        let decode = |s: &str| crate::url::percent_decode(s.as_bytes());
        let pair = [decode(&url.username), b":".to_vec(), decode(&url.password)].concat();
        request += &format!(
            "Authorization: Basic {}\r\n",
            crate::encoding::to_base64(&pair)
        );
    }
    request += "\r\n";
    stream.write_all(request.as_bytes())?;
    read_response(BufReader::new(stream))
}

fn read_line(input: &mut impl BufRead) -> std::io::Result<Vec<u8>> {
    let mut line = Vec::new();
    // Longer than any server sends.
    input.take(1 << 20).read_until(b'\n', &mut line)?;
    if line.ends_with(b"\n") {
        Ok(line)
    } else {
        Err(std::io::ErrorKind::UnexpectedEof.into())
    }
}

fn read_response(mut input: impl BufRead) -> std::io::Result<Response> {
    let bad = || std::io::Error::from(std::io::ErrorKind::InvalidData);
    loop {
        let line = String::from_utf8_lossy(&read_line(&mut input)?).into_owned();
        let status = line
            .split_ascii_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok());
        let status: i32 = status
            .filter(|_| line.starts_with("HTTP/"))
            .ok_or_else(bad)?;
        let mut headers = Vec::new();
        let (mut length, mut is_chunked) = (None, false);
        loop {
            let line = read_line(&mut input)?;
            if line == b"\r\n" || line == b"\n" {
                break;
            }
            let text = String::from_utf8_lossy(&line).to_ascii_lowercase();
            if let Some((name, value)) = text.split_once(':') {
                match name {
                    "content-length" => length = value.trim().parse::<u64>().ok(),
                    "transfer-encoding" => is_chunked = value.trim().ends_with("chunked"),
                    _ => {}
                }
            }
            headers.extend_from_slice(&line);
        }
        if (100..200).contains(&status) {
            // Only an announcement of the real response.
            continue;
        }
        let mut body = Vec::new();
        if status == 204 || status == 304 {
        } else if is_chunked {
            loop {
                let line = String::from_utf8_lossy(&read_line(&mut input)?).into_owned();
                let size = line.split(';').next().unwrap_or("").trim();
                let size = u64::from_str_radix(size, 16).map_err(|_| bad())?;
                if size == 0 {
                    break;
                }
                let read = (&mut input).take(size).read_to_end(&mut body)?;
                if read as u64 != size {
                    return Err(std::io::ErrorKind::UnexpectedEof.into());
                }
                read_line(&mut input)?;
            }
        } else {
            match length {
                Some(length) => (&mut input).take(length).read_to_end(&mut body)?,
                None => input.read_to_end(&mut body)?,
            };
        }
        return Ok(Response {
            status,
            headers,
            body,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses() {
        let r = read_response(&b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;x\r\nde\r\n0\r\n\r\n"[..]);
        let r = r.unwrap();
        assert_eq!((r.status, &r.body[..]), (200, &b"abcde"[..]));
        assert_eq!(r.headers, b"Transfer-Encoding: chunked\r\n");
        let r = read_response(&b"HTTP/1.0 404 No\r\nContent-Length: 2\r\n\r\nnope"[..]).unwrap();
        assert_eq!((r.status, &r.body[..]), (404, &b"no"[..]));
        assert!(read_response(&b"SMTP\r\n"[..]).is_err());
    }
}
