//! Per-domain network access for the OS sandbox (`sandbox.allowedDomains`).
//!
//! Neither Seatbelt nor bubblewrap can filter by domain name, so the
//! sandbox cuts the network off as usual and leaves exactly one way out: an
//! HTTP proxy run by io that only connects to allowed hosts. Commands are
//! pointed at it with `HTTP_PROXY` / `HTTPS_PROXY` (and the lower-case and
//! `ALL_PROXY` forms); tools that ignore those variables simply can't
//! connect.
//!
//! - The proxy handles `CONNECT host:port` (HTTPS and anything tunnelled)
//!   and absolute-form plain-HTTP requests. A host is allowed when it equals
//!   an entry or is a subdomain of one (`github.com` covers
//!   `api.github.com`); `*.example.com` covers subdomains only. Everything
//!   else gets `403 Forbidden` with a note naming the setting.
//! - **macOS:** the Seatbelt profile denies all network access except
//!   connections to the proxy's localhost port.
//! - **Linux:** bubblewrap keeps `--unshare-net`. The proxy also listens on
//!   a Unix socket under `/tmp` (visible inside the sandbox), and a small
//!   bridge, the io binary run as `io __io-net-bridge`, forwards a localhost
//!   port inside the sandbox's network namespace to that socket.
//!
//! One proxy per distinct allowlist runs for the life of the process, on its
//! own thread and runtime.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The hidden subcommand that runs the Linux bridge.
pub const BRIDGE_SUBCOMMAND: &str = "__io-net-bridge";

/// Largest request head the proxy reads.
const MAX_HEAD: usize = 16 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Where a running proxy can be reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyRoute {
    /// Its localhost TCP port (and the port the Linux bridge listens on
    /// inside the sandbox).
    pub port: u16,
    /// Its Unix socket, for the Linux bridge.
    pub socket: PathBuf,
    /// The executable that runs the bridge (`io __io-net-bridge`); needed on
    /// Linux only.
    pub bridge: Option<PathBuf>,
    pub domains: Vec<String>,
}

/// Whether `host` may be reached under `domains`.
pub fn host_allowed(host: &str, domains: &[String]) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    domains.iter().any(|d| {
        let d = d.trim().trim_end_matches('.').to_ascii_lowercase();
        if d == "*" {
            return true;
        }
        match d.strip_prefix("*.") {
            Some(base) => host.len() > base.len() && host.ends_with(&format!(".{base}")),
            None => host == d || host.ends_with(&format!(".{d}")),
        }
    })
}

/// `host:port` → (host, port), IPv6 in brackets allowed.
fn split_host_port(authority: &str, default_port: u16) -> Option<(String, u16)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        let port = match rest[end + 1..].strip_prefix(':') {
            Some(p) => p.parse().ok()?,
            None => default_port,
        };
        return Some((host.to_string(), port));
    }
    match authority.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => Some((h.to_string(), p.parse().ok()?)),
        _ => Some((authority.to_string(), default_port)),
    }
}

/// What a request head asks for.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    /// `CONNECT host:port`.
    Tunnel(String, u16),
    /// A plain-HTTP request with an absolute URI.
    Forward(String, u16),
}

fn parse_head(head: &str) -> Result<Target, &'static str> {
    let line = head.lines().next().unwrap_or("");
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return Err("malformed request");
    };
    if method.eq_ignore_ascii_case("CONNECT") {
        let (h, p) = split_host_port(target, 443).ok_or("bad CONNECT target")?;
        return Ok(Target::Tunnel(h, p));
    }
    let rest = target
        .strip_prefix("http://")
        .ok_or("only absolute http:// URLs and CONNECT are proxied")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let (h, p) = split_host_port(authority, 80).ok_or("bad URL")?;
    if h.is_empty() {
        return Err("bad URL");
    }
    Ok(Target::Forward(h, p))
}

async fn reply<S: AsyncWrite + Unpin>(stream: &mut S, status: &str, body: &str) {
    let msg = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(msg.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Serve one client connection.
async fn handle<S: AsyncRead + AsyncWrite + Unpin>(mut client: S, domains: &[String]) {
    let mut buf = Vec::with_capacity(4096);
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > MAX_HEAD {
            return reply(&mut client, "431 Request Header Fields Too Large", "").await;
        }
        let mut chunk = [0u8; 4096];
        match client.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let target = match parse_head(&head) {
        Ok(t) => t,
        Err(why) => {
            return reply(
                &mut client,
                "400 Bad Request",
                &format!("io sandbox proxy: {why}\n"),
            )
            .await
        }
    };
    let (host, port, tunnel) = match &target {
        Target::Tunnel(h, p) => (h.clone(), *p, true),
        Target::Forward(h, p) => (h.clone(), *p, false),
    };
    if !host_allowed(&host, domains) {
        tracing::info!("sandbox proxy refused {host}:{port}");
        return reply(
            &mut client,
            "403 Forbidden",
            &format!("io sandbox: {host} is not in sandbox.allowedDomains\n"),
        )
        .await;
    }
    let upstream = tokio::time::timeout(
        CONNECT_TIMEOUT,
        tokio::net::TcpStream::connect((host.as_str(), port)),
    )
    .await;
    let mut upstream = match upstream {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            return reply(
                &mut client,
                "502 Bad Gateway",
                &format!("io sandbox proxy: {host}:{port}: {e}\n"),
            )
            .await
        }
        Err(_) => return reply(&mut client, "504 Gateway Timeout", "").await,
    };
    if tunnel {
        if client
            .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .await
            .is_err()
        {
            return;
        }
        // Anything the client sent after the CONNECT head belongs upstream.
        if upstream.write_all(&buf[head_end..]).await.is_err() {
            return;
        }
    } else if upstream.write_all(&buf).await.is_err() {
        return;
    }
    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
}

/// Running proxies by allowlist.
static PROXIES: Mutex<Option<HashMap<Vec<String>, ProxyRoute>>> = Mutex::new(None);

fn socket_dir() -> PathBuf {
    // `/tmp` is writable and visible inside both sandboxes.
    if Path::new("/tmp").is_dir() {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    }
}

/// The proxy for `domains`, started on first use. `bridge` is the io
/// executable for the Linux bridge.
pub fn start(domains: &[String], bridge: Option<PathBuf>) -> std::io::Result<ProxyRoute> {
    let mut key: Vec<String> = domains
        .iter()
        .map(|d| d.trim().to_ascii_lowercase())
        .collect();
    key.sort();
    key.dedup();
    let mut guard = PROXIES.lock().unwrap();
    let map = guard.get_or_insert_with(HashMap::new);
    if let Some(route) = map.get(&key) {
        return Ok(ProxyRoute {
            bridge,
            ..route.clone()
        });
    }
    let tcp = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    tcp.set_nonblocking(true)?;
    let port = tcp.local_addr()?.port();
    let socket = socket_dir().join(format!("io-netproxy-{}-{port}.sock", std::process::id()));
    let _ = std::fs::remove_file(&socket);
    #[cfg(unix)]
    let unix = {
        let l = std::os::unix::net::UnixListener::bind(&socket)?;
        l.set_nonblocking(true)?;
        l
    };
    let allow = key.clone();
    std::thread::Builder::new()
        .name("io-netproxy".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    tracing::warn!("sandbox proxy: {e}");
                    return;
                }
            };
            rt.block_on(async move {
                let allow = std::sync::Arc::new(allow);
                let tcp = match tokio::net::TcpListener::from_std(tcp) {
                    Ok(l) => l,
                    Err(e) => return tracing::warn!("sandbox proxy: {e}"),
                };
                #[cfg(unix)]
                let unix = match tokio::net::UnixListener::from_std(unix) {
                    Ok(l) => l,
                    Err(e) => return tracing::warn!("sandbox proxy: {e}"),
                };
                loop {
                    #[cfg(unix)]
                    tokio::select! {
                        Ok((s, _)) = tcp.accept() => {
                            let a = allow.clone();
                            tokio::spawn(async move { handle(s, &a).await });
                        }
                        Ok((s, _)) = unix.accept() => {
                            let a = allow.clone();
                            tokio::spawn(async move { handle(s, &a).await });
                        }
                    }
                    #[cfg(not(unix))]
                    if let Ok((s, _)) = tcp.accept().await {
                        let a = allow.clone();
                        tokio::spawn(async move { handle(s, &a).await });
                    }
                }
            });
        })?;
    let route = ProxyRoute {
        port,
        socket,
        bridge: None,
        domains: key.clone(),
    };
    map.insert(key, route.clone());
    Ok(ProxyRoute { bridge, ..route })
}

/// Environment variables that send HTTP clients through the proxy.
pub fn proxy_env(route: &ProxyRoute) -> Vec<(String, String)> {
    let url = format!("http://127.0.0.1:{}", route.port);
    let mut env: Vec<(String, String)> = [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ]
    .iter()
    .map(|k| (k.to_string(), url.clone()))
    .collect();
    env.push(("NO_PROXY".into(), String::new()));
    env.push(("no_proxy".into(), String::new()));
    env
}

/// The shell lines that start the bridge inside a Linux sandbox and wait
/// for it, put in front of the command.
pub fn bridge_prelude(route: &ProxyRoute) -> Option<String> {
    let bridge = route.bridge.as_ref()?;
    let ready = socket_dir().join(format!(
        "io-bridge-{}-{}.ready",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let q = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', r"'\''"));
    Some(format!(
        "{bridge} {sub} {sock} {port} {ready} &\n\
         i=0; while [ ! -e {ready} ] && [ $i -lt 300 ]; do sleep 0.01; i=$((i+1)); done; rm -f {ready}\n",
        bridge = q(bridge),
        sub = BRIDGE_SUBCOMMAND,
        sock = q(&route.socket),
        port = route.port,
        ready = q(&ready),
    ))
}

/// The bridge itself (`io __io-net-bridge SOCKET PORT READY_FILE`): listen
/// on `127.0.0.1:PORT` and pipe each connection to the Unix socket. Runs
/// until its sandbox ends.
#[cfg(unix)]
pub fn run_bridge(args: &[String]) -> std::io::Result<()> {
    use std::io::Write;
    let [socket, port, ready] = args else {
        return Err(std::io::Error::other(
            "usage: io __io-net-bridge SOCKET PORT READY_FILE",
        ));
    };
    let port: u16 = port.parse().map_err(std::io::Error::other)?;
    let listener = std::net::TcpListener::bind(("127.0.0.1", port))?;
    std::fs::File::create(ready)?.flush()?;
    for conn in listener.incoming() {
        let Ok(client) = conn else { continue };
        let socket = socket.clone();
        std::thread::spawn(move || {
            let Ok(upstream) = std::os::unix::net::UnixStream::connect(&socket) else {
                return;
            };
            let (Ok(mut c2), Ok(mut u2)) = (client.try_clone(), upstream.try_clone()) else {
                return;
            };
            let (mut c1, mut u1) = (client, upstream);
            let t = std::thread::spawn(move || {
                let _ = std::io::copy(&mut c2, &mut u2);
                let _ = u2.shutdown(std::net::Shutdown::Write);
            });
            let _ = std::io::copy(&mut u1, &mut c1);
            let _ = c1.shutdown(std::net::Shutdown::Write);
            let _ = t.join();
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn list(d: &[&str]) -> Vec<String> {
        d.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn hosts_match_domains_and_subdomains() {
        let l = list(&["github.com", "*.npmjs.org", "127.0.0.1"]);
        assert!(host_allowed("github.com", &l));
        assert!(host_allowed("API.GitHub.com.", &l));
        assert!(!host_allowed("evilgithub.com", &l));
        assert!(!host_allowed("github.com.evil.net", &l));
        assert!(host_allowed("registry.npmjs.org", &l));
        assert!(!host_allowed("npmjs.org", &l));
        assert!(host_allowed("127.0.0.1", &l));
        assert!(!host_allowed("127.0.0.2", &l));
        assert!(host_allowed("anything", &list(&["*"])));
    }

    #[test]
    fn request_heads_parse() {
        assert_eq!(
            parse_head("CONNECT github.com:443 HTTP/1.1\r\nHost: x\r\n\r\n"),
            Ok(Target::Tunnel("github.com".into(), 443))
        );
        assert_eq!(
            parse_head("GET http://user:pw@example.com:8080/a?b HTTP/1.1\r\n\r\n"),
            Ok(Target::Forward("example.com".into(), 8080))
        );
        assert_eq!(
            parse_head("GET http://example.com/ HTTP/1.1\r\n\r\n"),
            Ok(Target::Forward("example.com".into(), 80))
        );
        assert_eq!(
            parse_head("CONNECT [::1]:22 HTTP/1.1\r\n\r\n"),
            Ok(Target::Tunnel("::1".into(), 22))
        );
        assert!(parse_head("GET /relative HTTP/1.1\r\n\r\n").is_err());
        assert!(parse_head("\r\n").is_err());
    }

    /// An upstream that answers every connection with "hello <first line>".
    async fn upstream() -> u16 {
        let l = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 1024];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let first = String::from_utf8_lossy(&buf[..n])
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_string();
                    let _ = s.write_all(format!("hello {first}").as_bytes()).await;
                });
            }
        });
        port
    }

    async fn exchange(port: u16, request: &str, then: Option<&str>) -> String {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        s.write_all(request.as_bytes()).await.unwrap();
        if let Some(t) = then {
            // Read the 200 line first, then talk through the tunnel.
            let mut buf = vec![0u8; 256];
            let n = s.read(&mut buf).await.unwrap();
            assert!(String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/1.1 200"));
            s.write_all(t.as_bytes()).await.unwrap();
        }
        // Read until the peer closes, keeping what arrived even if it never
        // does (a cancelled read_to_string would drop it).
        let mut out = Vec::new();
        let mut buf = [0u8; 1024];
        while let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(5), s.read(&mut buf)).await {
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    #[tokio::test]
    async fn the_proxy_tunnels_and_forwards_only_allowed_hosts() {
        let up = upstream().await;
        let route = start(&list(&["127.0.0.1", "proxy-test.invalid"]), None).unwrap();
        // Same allowlist (any order) → same proxy.
        assert_eq!(
            start(&list(&["proxy-test.invalid", "127.0.0.1"]), None)
                .unwrap()
                .port,
            route.port
        );
        let tunnel = exchange(
            route.port,
            &format!("CONNECT 127.0.0.1:{up} HTTP/1.1\r\n\r\n"),
            Some("ping\r\n"),
        )
        .await;
        assert_eq!(tunnel, "hello ping");
        let forward = exchange(
            route.port,
            &format!("GET http://127.0.0.1:{up}/x HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"),
            None,
        )
        .await;
        assert_eq!(
            forward,
            format!("hello GET http://127.0.0.1:{up}/x HTTP/1.1")
        );
        let refused = exchange(route.port, "CONNECT example.com:443 HTTP/1.1\r\n\r\n", None).await;
        assert!(refused.starts_with("HTTP/1.1 403"), "{refused}");
        assert!(refused.contains("example.com is not in sandbox.allowedDomains"));
        let bad = exchange(route.port, "GET /x HTTP/1.1\r\n\r\n", None).await;
        assert!(bad.starts_with("HTTP/1.1 400"), "{bad}");

        // The Unix socket serves the same proxy.
        #[cfg(unix)]
        {
            let mut s = tokio::net::UnixStream::connect(&route.socket)
                .await
                .unwrap();
            s.write_all(b"CONNECT nope.example:443 HTTP/1.1\r\n\r\n")
                .await
                .unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).await.unwrap();
            assert!(out.starts_with("HTTP/1.1 403"));
        }
    }

    /// The bridge forwards a TCP port to the proxy's Unix socket, as it
    /// does inside a Linux sandbox.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_bridge_carries_connections_to_the_proxy() {
        let up = upstream().await;
        let route = start(&list(&["127.0.0.1", "bridge-test.invalid"]), None).unwrap();
        let port = {
            let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            l.local_addr().unwrap().port()
        };
        let ready = std::env::temp_dir().join(format!("io-bridge-test-{}", uuid::Uuid::new_v4()));
        let args = vec![
            route.socket.display().to_string(),
            port.to_string(),
            ready.display().to_string(),
        ];
        std::thread::spawn(move || run_bridge(&args));
        for _ in 0..200 {
            if ready.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(ready.exists(), "the bridge never signalled it was ready");
        std::fs::remove_file(&ready).ok();
        let tunnel = exchange(
            port,
            &format!("CONNECT 127.0.0.1:{up} HTTP/1.1\r\n\r\n"),
            Some("via bridge\r\n"),
        )
        .await;
        assert_eq!(tunnel, "hello via bridge");
    }

    #[test]
    fn proxy_env_points_every_client_variable_at_the_proxy() {
        let route = ProxyRoute {
            port: 4242,
            socket: PathBuf::from("/tmp/x.sock"),
            bridge: Some(PathBuf::from("/usr/bin/io")),
            domains: vec![],
        };
        let env = proxy_env(&route);
        for k in ["HTTP_PROXY", "https_proxy", "ALL_PROXY"] {
            assert!(
                env.contains(&(k.to_string(), "http://127.0.0.1:4242".to_string())),
                "{k}"
            );
        }
        let prelude = bridge_prelude(&route).unwrap();
        assert!(prelude
            .starts_with("'/usr/bin/io' __io-net-bridge '/tmp/x.sock' 4242 '/tmp/io-bridge-"));
        assert!(bridge_prelude(&ProxyRoute {
            bridge: None,
            ..route
        })
        .is_none());
    }
}
