//! «Связь с нейросетями»: where a connection to each AI service stops, layer by
//! layer, and what that means.
//!
//! Russian filtering breaks a connection at different layers, and each needs a
//! different fix: a name that does not resolve, a TCP connection that never
//! opens, a TLS handshake reset by the server name, or - since 2025 - a
//! connection that opens and then freezes after the first few kilobytes (the
//! TSPU's packet limit toward foreign hosting networks; te-st.org, 2026-11-30).
//! The service itself may also answer with a refusal for the region. So each
//! host is probed in order - DNS, TCP, TLS, a body big enough to cross the
//! freeze threshold, the answer - and the first layer that fails is reported.
//!
//! Read-only: one HTTPS GET per host, no account, no cookies, nothing changed
//! in the network. Hosts are probed in parallel, each with its own timeouts.

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use rustls::ClientConnection;

use crate::route_check::Path;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
/// How long a connection may go silent before it counts as frozen. Longer than
/// a slow server takes to start answering, shorter than a user waits.
const STALL: Duration = Duration::from_secs(8);
/// Read this much of a body that is big enough: beyond the ~33 KB the freeze
/// was measured at on home lines, so a frozen route cannot pass.
const VOLUME: usize = 128 * 1024;
const SMALL: usize = 16 * 1024;

pub struct Target {
    pub name: &'static str,
    pub host: &'static str,
    path: &'static str,
    /// The page is large enough to test the freeze threshold.
    volume: bool,
}

/// One host per service, chosen for a stable answer without an account:
/// measured 2026-12-03 (`cloudcode-pa` 404 page, `api.*` 401 JSON, the rest
/// large HTML). `claude.ai` answers a Cloudflare browser check, so Claude is
/// probed through its API host.
pub const TARGETS: [Target; 6] = [
    Target { name: "Antigravity и Gemini API", host: "cloudcode-pa.googleapis.com", path: "/", volume: false },
    Target { name: "Gemini", host: "gemini.google.com", path: "/", volume: true },
    Target { name: "ChatGPT", host: "chatgpt.com", path: "/", volume: true },
    Target { name: "OpenAI API", host: "api.openai.com", path: "/v1/models", volume: false },
    Target { name: "Claude API", host: "api.anthropic.com", path: "/v1/models", volume: false },
    Target { name: "Hugging Face", host: "huggingface.co", path: "/", volume: true },
];

/// Where a probe stopped, or what it got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The name did not resolve.
    NoDns,
    /// The name resolved to an address that is not a server on the internet: a
    /// resolver's block stub.
    Stub(IpAddr),
    TcpRefused,
    TcpTimeout,
    TcpOther(String),
    /// The handshake was cut: what filtering by server name looks like.
    TlsReset,
    TlsTimeout,
    /// The certificate did not check out: something between here and the
    /// server decrypts HTTPS (an antivirus, a corporate proxy).
    TlsCert(String),
    TlsOther(String),
    /// The connection went silent after `bytes` of the answer.
    Frozen { bytes: usize },
    /// The service refused the region.
    Region,
    /// Cloudflare's browser check: the network got through.
    Challenge,
    ServerError(u16),
    Ok { status: u16, bytes: usize, volume: bool },
}

impl Outcome {
    /// Reached the service and got an answer from it.
    pub fn reached(&self) -> bool {
        matches!(self, Outcome::Ok { .. } | Outcome::Challenge | Outcome::Region | Outcome::ServerError(_))
    }

    /// Stopped by the network before the service could answer.
    fn network_failure(&self) -> bool {
        matches!(
            self,
            Outcome::NoDns
                | Outcome::Stub(_)
                | Outcome::TcpRefused
                | Outcome::TcpTimeout
                | Outcome::TcpOther(_)
                | Outcome::TlsReset
                | Outcome::TlsTimeout
                | Outcome::TlsOther(_)
        )
    }

    /// One short phrase for the row.
    pub fn text(&self) -> String {
        match self {
            Outcome::NoDns => "имя не находится (DNS)".into(),
            Outcome::Stub(ip) => format!("DNS вернул заглушку {ip}"),
            Outcome::TcpRefused => "сервер отклонил подключение".into(),
            Outcome::TcpTimeout => "подключение не открывается".into(),
            Outcome::TcpOther(e) => format!("ошибка подключения: {e}"),
            Outcome::TlsReset => "обрыв на TLS-рукопожатии".into(),
            Outcome::TlsTimeout => "TLS-рукопожатие зависло".into(),
            Outcome::TlsCert(_) => "сертификат подменён".into(),
            Outcome::TlsOther(e) => format!("ошибка TLS: {e}"),
            Outcome::Frozen { bytes } => format!("зависло после {}", size(*bytes)),
            Outcome::Region => "сервис отказал по региону".into(),
            Outcome::Challenge => "доступен (проверка браузера)".into(),
            Outcome::ServerError(code) => format!("сбой сервиса, код {code}"),
            Outcome::Ok { bytes, volume: true, .. } => format!("доступен, получено {}", size(*bytes)),
            Outcome::Ok { .. } => "доступен".into(),
        }
    }
}

fn size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} Б")
    } else {
        format!("{} КБ", bytes / 1024)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub name: &'static str,
    pub host: &'static str,
    pub ip: Option<IpAddr>,
    pub outcome: Outcome,
    pub ms: u128,
}

impl Probe {
    /// The address is a fake one a local proxy or the router's DNS hands out
    /// (198.18.0.0/15, Clash and others): whatever holds it routes the traffic.
    pub fn fake_ip(&self) -> bool {
        self.ip.is_some_and(is_fake_ip)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub probes: Vec<Probe>,
    /// A tunnel holds this machine's default route.
    pub vpn_default: bool,
    /// The interface each probe's address is routed through, by name, and
    /// whether it is a tunnel. Same order as `probes`; `None` without an address.
    pub paths: Vec<Option<Path>>,
}

fn is_fake_ip(ip: IpAddr) -> bool {
    matches!(ip.to_canonical(), IpAddr::V4(v4) if v4.octets()[0] == 198 && (v4.octets()[1] & 0xfe) == 18)
}

/// An address no public server has: what block stubs resolve to.
fn is_stub(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            !is_fake_ip(ip)
                && (v4.is_unspecified() || v4.is_loopback() || v4.is_private() || v4.is_link_local())
        }
        IpAddr::V6(v6) => v6.is_unspecified() || v6.is_loopback(),
    }
}

/// What the service's answer means. `body` is the start of it.
fn classify_answer(status: u16, body: &str, bytes: usize, volume: bool) -> Outcome {
    let low = body.to_ascii_lowercase();
    // OpenAI's documented code for an unsupported country; 451 is a server
    // refusing on legal grounds.
    if low.contains("unsupported_country_region_territory") || status == 451 {
        return Outcome::Region;
    }
    if status == 403 && (low.contains("just a moment") || low.contains("challenge-platform")) {
        return Outcome::Challenge;
    }
    if status >= 500 {
        return Outcome::ServerError(status);
    }
    Outcome::Ok { status, bytes, volume }
}

/// What reading the answer found: the status and start of the body, how much
/// came, and whether it stopped by going silent.
#[derive(Debug, PartialEq, Eq)]
struct Read_ {
    head: Vec<u8>,
    bytes: usize,
    stalled: bool,
}

/// Reads until `limit`, the end, or `STALL` of silence (the socket's read
/// timeout). Generic so the freeze logic is testable over plain TCP.
fn read_answer(r: &mut impl Read, limit: usize) -> io::Result<Read_> {
    let mut head = Vec::new();
    let mut bytes = 0;
    let mut buf = [0u8; 16 * 1024];
    loop {
        match r.read(&mut buf) {
            Ok(0) => return Ok(Read_ { head, bytes, stalled: false }),
            Ok(n) => {
                if head.len() < 8 * 1024 {
                    head.extend_from_slice(&buf[..n.min(8 * 1024 - head.len())]);
                }
                bytes += n;
                if bytes >= limit {
                    return Ok(Read_ { head, bytes, stalled: false });
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                return Ok(Read_ { head, bytes, stalled: true });
            }
            // No close_notify: the server simply closed. Done.
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                return Ok(Read_ { head, bytes, stalled: false });
            }
            Err(e) => return Err(e),
        }
    }
}

fn status_of(head: &[u8]) -> Option<u16> {
    let line = head.split(|b| *b == b'\n').next()?;
    let line = std::str::from_utf8(line).ok()?;
    line.split_whitespace().nth(1)?.parse().ok()
}

fn body_of(head: &[u8]) -> String {
    let at = head.windows(4).position(|w| w == b"\r\n\r\n").map_or(0, |p| p + 4);
    String::from_utf8_lossy(&head[at..]).into_owned()
}

fn tls_failure(e: &io::Error) -> Outcome {
    if let Some(tls) = e.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>()) {
        return match tls {
            rustls::Error::InvalidCertificate(c) => Outcome::TlsCert(format!("{c:?}")),
            other => Outcome::TlsOther(other.to_string()),
        };
    }
    match e.kind() {
        io::ErrorKind::ConnectionReset
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::BrokenPipe
        | io::ErrorKind::UnexpectedEof => Outcome::TlsReset,
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => Outcome::TlsTimeout,
        _ => Outcome::TlsOther(e.to_string()),
    }
}

/// Probes one target, layer by layer.
pub fn probe(t: &Target) -> Probe {
    let started = Instant::now();
    let (ip, outcome) = probe_layers(t);
    Probe {
        name: t.name,
        host: t.host,
        ip,
        outcome,
        ms: started.elapsed().as_millis(),
    }
}

fn probe_layers(t: &Target) -> (Option<IpAddr>, Outcome) {
    // The first address the system gives: the one a client would use.
    let Some(addr) = (t.host, 443).to_socket_addrs().ok().and_then(|mut a| a.next()) else {
        return (None, Outcome::NoDns);
    };
    let ip = addr.ip().to_canonical();
    if is_stub(ip) {
        return (Some(ip), Outcome::Stub(ip));
    }
    let mut sock = match TcpStream::connect_timeout(&SocketAddr::new(ip, 443), CONNECT_TIMEOUT) {
        Ok(s) => s,
        Err(e) => {
            let o = match e.kind() {
                io::ErrorKind::ConnectionRefused => Outcome::TcpRefused,
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Outcome::TcpTimeout,
                _ => Outcome::TcpOther(e.to_string()),
            };
            return (Some(ip), o);
        }
    };
    sock.set_read_timeout(Some(STALL)).ok();
    sock.set_write_timeout(Some(STALL)).ok();
    let Ok(name) = ServerName::try_from(t.host.to_string()) else {
        return (Some(ip), Outcome::TlsOther("имя сервера".into()));
    };
    let mut conn = match ClientConnection::new(crate::update::tls_config(), name) {
        Ok(c) => c,
        Err(e) => return (Some(ip), Outcome::TlsOther(e.to_string())),
    };
    while conn.is_handshaking() {
        if let Err(e) = conn.complete_io(&mut sock) {
            return (Some(ip), tls_failure(&e));
        }
    }
    let mut stream = rustls::Stream::new(&mut conn, &mut sock);
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: ag_unlocker/{}\r\nAccept: */*\r\n\
         Accept-Encoding: identity\r\nConnection: close\r\n\r\n",
        t.path,
        t.host,
        crate::update::current_version()
    );
    if let Err(e) = stream.write_all(req.as_bytes()).and_then(|_| stream.flush()) {
        return (Some(ip), tls_failure(&e));
    }
    let limit = if t.volume { VOLUME } else { SMALL };
    let read = match read_answer(&mut stream, limit) {
        Ok(r) => r,
        Err(e) => return (Some(ip), tls_failure(&e)),
    };
    let Some(status) = status_of(&read.head) else {
        // Nothing usable came: silent after the handshake, or cut.
        return (Some(ip), if read.stalled { Outcome::Frozen { bytes: read.bytes } } else { Outcome::TlsReset });
    };
    // A big page that stopped short and silent: frozen, whatever its status.
    if read.stalled && t.volume {
        return (Some(ip), Outcome::Frozen { bytes: read.bytes });
    }
    let volume = t.volume && read.bytes >= 64 * 1024;
    (Some(ip), classify_answer(status, &body_of(&read.head), read.bytes, volume))
}

/// Probes every target at once. Blocking: up to about 25 s on a bad network.
pub fn run() -> Report {
    let handles: Vec<_> = TARGETS
        .iter()
        .map(|t| std::thread::spawn(move || probe(t)))
        .collect();
    let probes: Vec<Probe> = handles
        .into_iter()
        .zip(TARGETS.iter())
        .map(|(h, t)| {
            h.join().unwrap_or(Probe {
                name: t.name,
                host: t.host,
                ip: None,
                outcome: Outcome::TlsOther("проверка прервалась".into()),
                ms: 0,
            })
        })
        .collect();
    let ips: Vec<IpAddr> = probes.iter().filter_map(|p| p.ip).collect();
    let (vpn_default, found) = crate::route_check::paths_to(&ips);
    let mut found = found.into_iter();
    let paths = probes.iter().map(|p| p.ip.and_then(|_| found.next())).collect();
    Report { probes, vpn_default, paths }
}

/// What to tell the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Advice {
    pub ok: bool,
    pub title: String,
    pub detail: String,
}

fn names(probes: &[&Probe]) -> String {
    probes.iter().map(|p| p.name).collect::<Vec<_>>().join(", ")
}

impl Report {
    fn via_tunnel(&self, i: usize) -> bool {
        matches!(self.paths.get(i), Some(Some(Path::Tunnel(_))))
    }

    /// Traffic goes through something that may carry it elsewhere: a tunnel
    /// here, or a proxy/router handing out fake addresses.
    fn carried(&self) -> bool {
        self.vpn_default
            || (0..self.probes.len()).any(|i| self.via_tunnel(i))
            || self.probes.iter().any(Probe::fake_ip)
    }

    /// The verdict, worst problem first: the one the user can act on now.
    pub fn advice(&self) -> Advice {
        let all = self.probes.iter().collect::<Vec<_>>();
        let with = |f: fn(&Outcome) -> bool| -> Vec<&Probe> {
            all.iter().copied().filter(|p| f(&p.outcome)).collect()
        };
        let carried = self.carried();

        let cert = with(|o| matches!(o, Outcome::TlsCert(_)));
        if !cert.is_empty() {
            return Advice {
                ok: false,
                title: "Кто-то подменяет сертификаты".into(),
                detail: format!(
                    "{}: сертификат сервера не прошёл проверку. Так бывает, когда антивирус \
                     проверяет HTTPS или трафик идёт через корпоративный прокси. Отключите проверку \
                     HTTPS в антивирусе или проверьте в другой сети.",
                    names(&cert)
                ),
            };
        }

        let frozen = with(|o| matches!(o, Outcome::Frozen { .. }));
        if !frozen.is_empty() {
            let detail = if carried {
                "Соединение открывается и замирает на первых килобайтах. Так ТСПУ ограничивает \
                 TCP к сетям крупных зарубежных хостингов (Hetzner, OVH, DigitalOcean и другие), \
                 и похоже, ваш VPN-сервер в такой сети. Смена протокола поверх TCP обычно не \
                 помогает: нужен сервер в другой сети или протокол поверх UDP."
            } else {
                "Соединение открывается и замирает на первых килобайтах: так провайдер \
                 ограничивает этот сервис. Нужен VPN; список доменов для него — в карточке ниже."
            };
            return Advice {
                ok: false,
                title: format!("Зависает: {}", names(&frozen)),
                detail: detail.into(),
            };
        }

        let blocked = with(Outcome::network_failure);
        if !blocked.is_empty() {
            let stage = if blocked.iter().any(|p| matches!(p.outcome, Outcome::TlsReset | Outcome::TlsTimeout)) {
                " Обрыв на TLS-рукопожатии похож на блокировку по имени сайта."
            } else if blocked.iter().any(|p| matches!(p.outcome, Outcome::NoDns | Outcome::Stub(_))) {
                " Проблема уже на DNS: имя не находится или ведёт на заглушку."
            } else {
                ""
            };
            // A fake-IP resolver answers every name and its proxy cuts what it
            // cannot carry: the layer seen here may be the proxy's, not the ISP's.
            let stage = if blocked.iter().any(|p| p.fake_ip()) {
                " Адреса выдаёт прокси или роутер (fake-IP), поэтому обрыв может быть на его стороне."
            } else {
                stage
            };
            if blocked.len() == all.len() && carried {
                return Advice {
                    ok: false,
                    title: "Через VPN нет связи с нейросетями".into(),
                    detail: format!(
                        "Ни один сервис не ответил, хотя трафик идёт через VPN или прокси. \
                         Скорее всего, недоступен сам VPN-сервер: переподключитесь, смените \
                         сервер или протокол.{stage}"
                    ),
                };
            }
            if blocked.len() == all.len() {
                return Advice {
                    ok: false,
                    title: "Нет связи ни с одним сервисом".into(),
                    detail: format!(
                        "Проверьте подключение к интернету. Если интернет работает, сервисы \
                         блокирует провайдер: нужен VPN.{stage}"
                    ),
                };
            }
            let detail = if carried {
                format!(
                    "Остальные сервисы отвечают. Эти, вероятно, не попадают в VPN: добавьте их \
                     домены в раздельную маршрутизацию (карточка ниже).{stage}"
                )
            } else {
                format!("Похоже на блокировку у провайдера: нужен VPN.{stage}")
            };
            return Advice {
                ok: false,
                title: format!("Не открываются: {}", names(&blocked)),
                detail,
            };
        }

        let region = with(|o| matches!(o, Outcome::Region));
        if !region.is_empty() {
            return Advice {
                ok: false,
                title: format!("Отказывает сам сервис: {}", names(&region)),
                detail: "Сеть до сервиса работает, но он не обслуживает страну, из которой \
                         пришёл запрос. Это решение самого сервиса, а не блокировка в сети."
                    .into(),
            };
        }

        let failing = with(|o| matches!(o, Outcome::ServerError(_)));
        if !failing.is_empty() {
            return Advice {
                ok: false,
                title: format!("Сбой на стороне сервиса: {}", names(&failing)),
                detail: "Сеть работает, сервис отвечает ошибкой. Повторите позже.".into(),
            };
        }

        Advice {
            ok: true,
            title: "Связь с нейросетями в порядке".into(),
            detail: "Каждый сервис ответил, большие страницы пришли целиком. Вход в аккаунт и \
                     ответ модели эта проверка не проверяет: это видно только в самом сервисе."
                .into(),
        }
    }

    /// How each probe went, for the card and the journal.
    pub fn lines(&self) -> Vec<String> {
        self.probes
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let route = match (self.paths.get(i), p.fake_ip()) {
                    (_, true) => ", адрес от прокси или роутера".to_string(),
                    (Some(Some(Path::Tunnel(n))), _) => format!(", через туннель {n}"),
                    (Some(Some(Path::Direct(n))), _) => format!(", напрямую через {n}"),
                    _ => String::new(),
                };
                format!("{}: {}{route}", p.name, p.outcome.text())
            })
            .collect()
    }
}

pub const FLAG: &str = "--check-ai";

/// `--check-ai`: the same check, printed. Exit 0 when the verdict is fine.
pub fn handle_cli_flag() -> Option<i32> {
    if !std::env::args().skip(1).any(|a| a == FLAG) {
        return None;
    }
    let report = run();
    let advice = report.advice();
    let mut out = io::stdout();
    let _ = writeln!(out, "{}\n{}\n", advice.title, advice.detail);
    for line in report.lines() {
        let _ = writeln!(out, "  {line}");
    }
    Some(if advice.ok { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, TcpListener};

    fn probe(name: &'static str, outcome: Outcome) -> Probe {
        Probe { name, host: "h", ip: Some(Ipv4Addr::new(8, 8, 8, 8).into()), outcome, ms: 1 }
    }

    fn report(outcomes: Vec<Outcome>, tunnel: bool) -> Report {
        let n = outcomes.len();
        let path = if tunnel { Path::Tunnel("utun3".into()) } else { Path::Direct("en0".into()) };
        Report {
            probes: outcomes.into_iter().map(|o| probe("S", o)).collect(),
            vpn_default: tunnel,
            paths: vec![Some(path); n],
        }
    }

    fn ok() -> Outcome {
        Outcome::Ok { status: 200, bytes: 200_000, volume: true }
    }

    #[test]
    fn fake_ips_are_not_block_stubs() {
        assert!(is_fake_ip("198.18.0.199".parse().unwrap()));
        assert!(is_fake_ip("198.19.255.1".parse().unwrap()));
        assert!(!is_fake_ip("198.20.0.1".parse().unwrap()));
        assert!(!is_stub("198.18.0.199".parse().unwrap()));
        assert!(is_stub("127.0.0.1".parse().unwrap()));
        assert!(is_stub("0.0.0.0".parse().unwrap()));
        assert!(is_stub("10.10.34.35".parse().unwrap()));
        assert!(!is_stub("142.250.1.1".parse().unwrap()));
    }

    #[test]
    fn answers_are_read_as_measured() {
        // Measured 2026-12-03 from this network.
        let cf = "<!DOCTYPE html><html lang=\"en-US\"><head><title>Just a moment...</title>";
        assert_eq!(classify_answer(403, cf, 5367, false), Outcome::Challenge);
        let openai = r#"{"error":{"message":"Country, region, or territory not supported","code":"unsupported_country_region_territory"}}"#;
        assert_eq!(classify_answer(403, openai, 200, false), Outcome::Region);
        assert_eq!(classify_answer(451, "", 0, false), Outcome::Region);
        assert_eq!(classify_answer(503, "", 0, false), Outcome::ServerError(503));
        assert!(matches!(classify_answer(401, "{}", 151, false), Outcome::Ok { status: 401, .. }));
        assert_eq!(status_of(b"HTTP/1.1 404 Not Found\r\n\r\nx"), Some(404));
        assert_eq!(body_of(b"HTTP/1.1 200 OK\r\nA: b\r\n\r\nhello"), "hello");
    }

    /// A server that sends a few KB and goes silent is caught as frozen, and
    /// one that sends it all and closes is not. Plain TCP: the freeze is a
    /// property of the transport, not of TLS.
    #[test]
    fn a_connection_that_goes_silent_is_frozen() {
        for (silent, sent) in [(true, 10 * 1024), (false, 40 * 1024)] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let server = std::thread::spawn(move || {
                let (mut s, _) = listener.accept().unwrap();
                s.write_all(&vec![b'x'; sent]).unwrap();
                if silent {
                    std::thread::sleep(Duration::from_millis(1500));
                }
            });
            let mut c = TcpStream::connect(addr).unwrap();
            c.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
            let r = read_answer(&mut c, VOLUME).unwrap();
            assert_eq!(r.stalled, silent, "silent={silent}");
            assert_eq!(r.bytes, sent);
            server.join().unwrap();
        }
    }

    #[test]
    fn the_worst_problem_is_named_first() {
        let r = report(vec![ok(), Outcome::Frozen { bytes: 16_000 }, Outcome::TlsReset], true);
        let a = r.advice();
        assert!(!a.ok && a.title.starts_with("Зависает"), "{a:?}");
        assert!(a.detail.contains("VPN-сервер"));
        let direct = report(vec![ok(), Outcome::Frozen { bytes: 16_000 }], false).advice();
        assert!(direct.detail.contains("провайдер"));
        let cert = report(vec![Outcome::Frozen { bytes: 1 }, Outcome::TlsCert("x".into())], false);
        assert!(cert.advice().title.contains("сертификат"));
    }

    #[test]
    fn a_dead_vpn_is_told_apart_from_a_blocking_provider() {
        let all = vec![Outcome::TcpTimeout, Outcome::TlsReset];
        assert!(report(all.clone(), true).advice().title.contains("Через VPN"));
        assert!(report(all, false).advice().title.contains("Нет связи"));
        let some = report(vec![ok(), Outcome::TlsReset], true).advice();
        assert!(some.title.starts_with("Не открываются") && some.detail.contains("раздельную"));
    }

    #[test]
    fn a_service_refusal_is_not_called_a_network_block() {
        let a = report(vec![ok(), Outcome::Region], true).advice();
        assert!(a.title.contains("Отказывает сам сервис"));
        assert!(a.detail.contains("не блокировка"));
        let fine = report(vec![ok(), Outcome::Challenge, Outcome::Ok { status: 401, bytes: 150, volume: false }], false);
        assert!(fine.advice().ok);
    }

    /// Against real servers, so not in the regular run:
    /// `cargo test -- --ignored live_`.
    #[test]
    #[ignore]
    fn live_layers_are_told_apart() {
        let t = |host, volume| Target { name: "t", host, path: "/", volume };
        assert!(matches!(super::probe(&t("expired.badssl.com", false)).outcome, Outcome::TlsCert(_)));
        assert!(matches!(super::probe(&t("self-signed.badssl.com", false)).outcome, Outcome::TlsCert(_)));
        // A fake-IP resolver (Clash, some routers) answers every name, so a
        // missing one fails later, at the connection: measured 2026-12-03.
        let missing = super::probe(&t("no-such-host.invalid", false));
        if missing.fake_ip() {
            assert!(missing.outcome.network_failure(), "{missing:?}");
        } else {
            assert_eq!(missing.outcome, Outcome::NoDns);
        }
        let big = super::probe(&t("gemini.google.com", true));
        assert!(matches!(big.outcome, Outcome::Ok { volume: true, .. }), "{big:?}");
    }

    #[test]
    fn behind_a_fake_ip_proxy_the_cut_may_be_the_proxys() {
        let mut r = report(vec![ok(), Outcome::TlsReset], true);
        r.probes[1].ip = Some("198.18.5.66".parse().unwrap());
        assert!(r.advice().detail.contains("fake-IP"));
    }

    #[test]
    fn fake_ips_count_as_carried_traffic() {
        let mut r = report(vec![Outcome::TcpTimeout, Outcome::TcpTimeout], false);
        assert!(r.advice().title.contains("Нет связи"));
        for p in &mut r.probes {
            p.ip = Some("198.18.0.80".parse().unwrap());
        }
        assert!(r.advice().title.contains("Через VPN"));
        assert!(r.lines()[0].contains("адрес от прокси или роутера"));
    }
}
