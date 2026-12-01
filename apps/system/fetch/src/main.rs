//! `fetch [-v] [-o FILE] [--ca FILE] URL`: gets a URL over HTTP or HTTPS
//! and writes the body to standard output (or FILE).
//!
//! HTTPS goes through rustls, with ring for the cryptography and Mozilla's
//! root certificates (webpki-roots); `--ca` trusts the certificates in a
//! PEM file as well. Redirects are followed (at most five); chunked
//! bodies are decoded. `-v` shows the status line and headers on standard
//! error. Exits with 1 when the request fails or the status is not 2xx.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};

const REDIRECTS: usize = 5;
const TIMEOUT: Duration = Duration::from_secs(30);

struct Url {
    https: bool,
    host: String,
    port: u16,
    path: String,
}

fn parse(url: &str) -> Result<Url, String> {
    let (https, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (false, rest)
    } else {
        return Err(format!("{url}: only http:// and https:// URLs"));
    };
    let (authority, path) = match rest.find('/') {
        Some(slash) => (&rest[..slash], &rest[slash..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, port.parse().map_err(|_| format!("{url}: bad port"))?),
        None => (authority, if https { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err(format!("{url}: no host"));
    }
    Ok(Url {
        https,
        host: host.to_owned(),
        port,
        path: path.to_owned(),
    })
}

/// What the connection is: plain TCP or TLS over it.
trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

fn connect(url: &Url, tls: &Arc<rustls::ClientConfig>) -> Result<Box<dyn Stream>, String> {
    let addresses: Vec<_> = (url.host.as_str(), url.port)
        .to_socket_addrs()
        .map_err(|e| format!("{}: cannot find the address: {e}", url.host))?
        .collect();
    let mut last = format!("{}: no address", url.host);
    for address in addresses {
        match TcpStream::connect(address) {
            Ok(tcp) => {
                let _ = tcp.set_read_timeout(Some(TIMEOUT));
                if !url.https {
                    return Ok(Box::new(tcp));
                }
                let name = ServerName::try_from(url.host.clone())
                    .map_err(|e| format!("{}: {e}", url.host))?;
                let connection = rustls::ClientConnection::new(tls.clone(), name)
                    .map_err(|e| format!("TLS: {e}"))?;
                return Ok(Box::new(rustls::StreamOwned::new(connection, tcp)));
            }
            Err(error) => last = format!("{address}: {error}"),
        }
    }
    Err(last)
}

struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn get(url: &Url, tls: &Arc<rustls::ClientConfig>, verbose: bool) -> Result<Response, String> {
    let mut stream = connect(url, tls)?;
    let host = if (url.https && url.port == 443) || (!url.https && url.port == 80) {
        url.host.clone()
    } else {
        format!("{}:{}", url.host, url.port)
    };
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: jarvis-fetch/0.1\r\nAccept: */*\r\n\
         Connection: close\r\n\r\n",
        url.path
    );
    stream
        .write_all(request.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| format!("sending the request: {e}"))?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| format!("reading the answer: {e}"))?;
    if verbose {
        eprint!("{line}");
    }
    let status = line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| format!("not an HTTP answer: {}", line.trim_end()))?;
    let mut headers = Vec::new();
    loop {
        line.clear();
        reader
            .read_line(&mut line)
            .map_err(|e| format!("reading the headers: {e}"))?;
        if verbose {
            eprint!("{line}");
        }
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            headers.push((name.trim().to_owned(), value.trim().to_owned()));
        }
    }
    let mut response = Response {
        status,
        headers,
        body: Vec::new(),
    };
    let chunked = response
        .header("Transfer-Encoding")
        .is_some_and(|v| v.eq_ignore_ascii_case("chunked"));
    if chunked {
        loop {
            line.clear();
            reader
                .read_line(&mut line)
                .map_err(|e| format!("reading a chunk: {e}"))?;
            let size = usize::from_str_radix(line.trim().split(';').next().unwrap_or(""), 16)
                .map_err(|_| "a bad chunk size".to_string())?;
            if size == 0 {
                break;
            }
            let start = response.body.len();
            response.body.resize(start + size, 0);
            reader
                .read_exact(&mut response.body[start..])
                .map_err(|e| format!("reading a chunk: {e}"))?;
            line.clear();
            let _ = reader.read_line(&mut line);
        }
    } else if let Some(length) = response
        .header("Content-Length")
        .and_then(|v| v.parse().ok())
    {
        response.body.resize(length, 0);
        reader
            .read_exact(&mut response.body)
            .map_err(|e| format!("reading the body: {e}"))?;
    } else {
        read_to_end_tolerant(&mut reader, &mut response.body)?;
    }
    Ok(response)
}

/// Reads until the connection ends. A peer that closes without TLS's
/// goodbye ends the body all the same, as browsers allow.
fn read_to_end_tolerant(reader: &mut impl Read, body: &mut Vec<u8>) -> Result<(), String> {
    match reader.read_to_end(body) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(()),
        Err(e) => Err(format!("reading the body: {e}")),
    }
}

fn tls_config(extra_roots: Option<&str>) -> Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    if let Some(path) = extra_roots {
        let certificates = CertificateDer::pem_file_iter(path)
            .map_err(|e| format!("{path}: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("{path}: {e}"))?;
        let (added, _) = roots.add_parsable_certificates(certificates);
        if added == 0 {
            return Err(format!("{path}: no certificate in it"));
        }
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS: {e}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let (mut verbose, mut output, mut ca, mut url) = (false, None, None, None);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-v" => verbose = true,
            "-o" => output = Some(args.next().ok_or("-o needs a file")?),
            "--ca" => ca = Some(args.next().ok_or("--ca needs a file")?),
            _ if arg.starts_with('-') => {
                return Err("usage: fetch [-v] [-o FILE] [--ca FILE] URL".into());
            }
            _ => url = Some(arg),
        }
    }
    let mut url = url.ok_or("usage: fetch [-v] [-o FILE] [--ca FILE] URL")?;
    let tls = tls_config(ca.as_deref())?;
    for _ in 0..=REDIRECTS {
        let parsed = parse(&url)?;
        let response = get(&parsed, &tls, verbose)?;
        if (300..400).contains(&response.status)
            && let Some(location) = response.header("Location")
        {
            url = if location.starts_with("http://") || location.starts_with("https://") {
                location.to_owned()
            } else {
                let scheme = if parsed.https { "https" } else { "http" };
                format!("{scheme}://{}:{}{location}", parsed.host, parsed.port)
            };
            continue;
        }
        match &output {
            Some(path) => {
                std::fs::write(path, &response.body).map_err(|e| format!("{path}: {e}"))?
            }
            None => io::stdout()
                .write_all(&response.body)
                .map_err(|e| format!("writing: {e}"))?,
        }
        if !(200..300).contains(&response.status) {
            return Err(format!("the server answered {}", response.status));
        }
        return Ok(());
    }
    Err("too many redirects".into())
}

fn main() {
    if let Err(message) = run() {
        eprintln!("fetch: {message}");
        std::process::exit(1);
    }
}
