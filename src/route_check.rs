//! Where a request of Antigravity to Google really leaves this machine, for
//! IPv4 and IPv6 apart.
//!
//! The 400 `User location is not supported for the API use` is decided by
//! Google from the address the request arrives from, and nothing in the client
//! patch changes that: the user's own VPN has to carry the request. A VPN that
//! is "on" still lets it out the old way more often than it looks:
//!
//! - **IPv6 outside the tunnel.** An AmneziaWG config with `AllowedIPs =
//!   0.0.0.0/0` and no `::/0`, or a router that tunnels IPv4 and hands out the
//!   provider's IPv6. `*.googleapis.com` has AAAA records, and the Go language
//!   server dials IPv6 first when it has a route for it.
//! - **Split tunnelling.** "Only these sites", "all but these", a per-app
//!   exclusion - Google's names or addresses are not in the list.
//! - **An exit Google does not serve.** Hong Kong, or a VPS whose block Google
//!   places in Russia.
//!
//! So this measures three things and says which of them it is:
//! 1. the route the kernel picks toward the gate hosts' addresses, per family;
//! 2. the country the internet sees each family exit from (Cloudflare's trace,
//!    over that family only - the probe must not fall back to the other one);
//! 3. on macOS and Linux, the language server's own live connections: which
//!    family and which interface they really use.
//!
//! A tunnel counts as "the VPN" only when it holds the default route. Macs keep
//! system `utun`s, and corporate per-app tunnels carry a few addresses; calling
//! either the user's VPN would turn every Google route into "мимо VPN".

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::Duration;

/// The hosts the region gate answers on: the names the IDE and Desktop send
/// model requests to (`endpoint.rs`).
pub const GATE_HOSTS: [&str; 2] = [
    "daily-cloudcode-pa.googleapis.com",
    "cloudcode-pa.googleapis.com",
];

/// Plain-text `key=value` lines, `loc=` among them; dual-stack, no key, and
/// reachable from inside Russia.
const TRACE_HOST: &str = "www.cloudflare.com";
const TRACE_PATH: &str = "/cdn-cgi/trace";
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Addresses looked at per family: the answer rotates within one provider's
/// range, and a route never differs between them in practice.
const ADDRS_PER_FAMILY: usize = 4;

/// Public addresses used only for a route lookup, never contacted: whether the
/// default route of each family goes through a tunnel.
#[cfg_attr(target_os = "windows", allow(dead_code))]
const DEFAULT_PROBE_V4: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);
#[cfg_attr(target_os = "windows", allow(dead_code))]
const DEFAULT_PROBE_V6: Ipv6Addr = Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111);

/// Where Google does not serve Gemini / Code Assist. Not the whole list - the
/// places a VPN exit or a home line realistically ends up in.
const BLOCKED: &[&str] = &["RU", "BY", "CN", "HK", "MO", "IR", "KP", "CU", "SY"];

const COUNTRY_NAMES: &[(&str, &str)] = &[
    ("RU", "Россия"),
    ("BY", "Беларусь"),
    ("CN", "Китай"),
    ("HK", "Гонконг"),
    ("MO", "Макао"),
    ("IR", "Иран"),
    ("KP", "КНДР"),
    ("CU", "Куба"),
    ("SY", "Сирия"),
    ("KZ", "Казахстан"),
    ("UZ", "Узбекистан"),
    ("KG", "Киргизия"),
    ("AM", "Армения"),
    ("GE", "Грузия"),
    ("TR", "Турция"),
    ("AE", "ОАЭ"),
    ("NL", "Нидерланды"),
    ("DE", "Германия"),
    ("FI", "Финляндия"),
    ("SE", "Швеция"),
    ("PL", "Польша"),
    ("LV", "Латвия"),
    ("LT", "Литва"),
    ("EE", "Эстония"),
    ("FR", "Франция"),
    ("GB", "Великобритания"),
    ("CH", "Швейцария"),
    ("AT", "Австрия"),
    ("CZ", "Чехия"),
    ("ES", "Испания"),
    ("IT", "Италия"),
    ("RS", "Сербия"),
    ("US", "США"),
    ("CA", "Канада"),
    ("JP", "Япония"),
    ("SG", "Сингапур"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    V4,
    V6,
}

impl Family {
    pub fn label(self) -> &'static str {
        match self {
            Family::V4 => "IPv4",
            Family::V6 => "IPv6",
        }
    }

    /// An IPv4-mapped IPv6 address (`::ffff:a.b.c.d`) is IPv4: macOS hands
    /// those out for a v6 socket on a line without IPv6, and counting one as
    /// IPv6 would report a family the machine does not have.
    fn of(ip: &IpAddr) -> Family {
        match ip.to_canonical() {
            IpAddr::V4(_) => Family::V4,
            IpAddr::V6(_) => Family::V6,
        }
    }
}

/// Which way the kernel sends a packet toward Google.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Path {
    /// DNS gave no address of this family.
    NoAddress,
    /// Addresses, but no route: the client cannot use this family at all.
    NoRoute,
    /// Through a tunnel interface, named.
    Tunnel(String),
    /// Through an ordinary interface (Wi-Fi, Ethernet), named.
    Direct(String),
}

impl Path {
    pub fn reachable(&self) -> bool {
        matches!(self, Path::Tunnel(_) | Path::Direct(_))
    }

    /// How bad a path is for the gate: one address outside the tunnel is
    /// enough for a request to leave through it.
    fn rank(&self) -> u8 {
        match self {
            Path::NoAddress => 0,
            Path::NoRoute => 1,
            Path::Tunnel(_) => 2,
            Path::Direct(_) => 3,
        }
    }
}

/// One family's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Side {
    pub family: Family,
    pub path: Path,
    /// The exit country as Cloudflare sees it, `None` when not measured.
    pub exit: Option<String>,
    /// The probe to Cloudflare took another way than Google's addresses do, so
    /// its country is not where Google's requests come from.
    pub exit_elsewhere: bool,
}

/// One live connection of the language server to port 443.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conn {
    pub family: Family,
    pub tunnel: bool,
    pub iface: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// A tunnel holds this machine's default route: a full-tunnel VPN is on
    /// here. False with the VPN on a router, and with a per-app or per-site
    /// tunnel that does not carry the rest of the traffic.
    pub vpn_default: bool,
    pub v4: Side,
    pub v6: Side,
    /// Empty when the client is not running, or on Windows (not read there).
    pub live: Vec<Conn>,
}

/// What the measurement means, in order of how certain and how fixable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The VPN carries IPv4, and Google is reached over IPv6 outside it.
    Ipv6Bypass { iface: String, confirmed: bool },
    /// Google's addresses are routed past the tunnel.
    OutsideTunnel { iface: String, confirmed: bool },
    /// The family Google is reached over exits in a region Google refuses.
    BlockedExit {
        family: Family,
        country: String,
        /// The other family's exit, when it is a permitted one.
        other: Option<String>,
    },
    /// Neither family has a route to Google.
    NoRoute,
    /// Nothing wrong was found. `country` is the exit of the family used.
    Fine { country: Option<String> },
}

/// What Antigravity's own log says about the time of the check: the only
/// first-hand signal of the address its requests reach Google from. The exit
/// this module measures is Cloudflare's view of the general internet exit,
/// and a router that sends Google AI domains through another tunnel (the
/// owner's MikroTik, 2026-12-01: Google via KZ, Antigravity and Gemini via
/// NL) makes the two differ - so the log outranks the probe for Antigravity.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Evidence {
    /// An unanswered region refusal from about the time of the check.
    pub refused: bool,
    /// A model answer newer than any refusal, close to the check.
    pub answered: bool,
    /// The country Google itself named in a refusal ("Detected location").
    pub detected: Option<String>,
}

/// What to tell the user about a verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Advice {
    pub ok: bool,
    pub title: String,
    pub detail: String,
}

pub fn is_blocked(country: &str) -> bool {
    BLOCKED.contains(&country)
}

/// «Казахстан (KZ)», or the bare code for one not in the table.
pub fn country_text(code: &str) -> String {
    match COUNTRY_NAMES.iter().find(|(c, _)| *c == code) {
        Some((_, name)) => format!("{name} ({code})"),
        None => code.to_string(),
    }
}

impl Report {
    pub fn verdict(&self) -> Verdict {
        if self.vpn_default {
            // The client's own sockets first: they are what Google sees, and
            // a per-app exclusion is invisible to a route lookup.
            if let Some(c) = self.live.iter().find(|c| c.family == Family::V6 && !c.tunnel) {
                return Verdict::Ipv6Bypass {
                    iface: c.iface.clone(),
                    confirmed: true,
                };
            }
            if let Some(c) = self.live.iter().find(|c| !c.tunnel) {
                return Verdict::OutsideTunnel {
                    iface: c.iface.clone(),
                    confirmed: true,
                };
            }
            // Connections all inside the tunnel outrank a route that says the
            // other family would not be: they show which one the client uses.
            if self.live.is_empty() {
                if let (Path::Tunnel(_), Path::Direct(iface)) = (&self.v4.path, &self.v6.path) {
                    return Verdict::Ipv6Bypass {
                        iface: iface.clone(),
                        confirmed: false,
                    };
                }
                if let Path::Direct(iface) = &self.v4.path {
                    return Verdict::OutsideTunnel {
                        iface: iface.clone(),
                        confirmed: false,
                    };
                }
            }
        }
        // A tunnel carries the probe and not Google: split tunnelling by site,
        // whether or not the tunnel holds the default route.
        for side in [&self.v6, &self.v4] {
            if let Path::Direct(iface) = &side.path {
                if side.exit_elsewhere {
                    return Verdict::OutsideTunnel {
                        iface: iface.clone(),
                        confirmed: false,
                    };
                }
            }
        }
        // IPv6 first: the client prefers it whenever it has a route, so its
        // exit is the one Google sees.
        for side in [&self.v6, &self.v4] {
            let Some(country) = &side.exit else { continue };
            if side.path.reachable() && is_blocked(country) {
                let other = match side.family {
                    Family::V4 => &self.v6,
                    Family::V6 => &self.v4,
                };
                return Verdict::BlockedExit {
                    family: side.family,
                    country: country.clone(),
                    other: other.exit.clone().filter(|c| !is_blocked(c)),
                };
            }
        }
        if !self.v4.path.reachable() && !self.v6.path.reachable() {
            return Verdict::NoRoute;
        }
        let used = if self.v6.path.reachable() && self.v6.exit.is_some() {
            &self.v6
        } else {
            &self.v4
        };
        Verdict::Fine {
            country: used.exit.clone(),
        }
    }

    /// The advice, read together with what Antigravity's log says. A clean
    /// route under live refusals is not "в порядке", and a probe exit Google
    /// refuses is not an alarm while Antigravity's model answers: its requests
    /// then leave another way than the probe's.
    pub fn advice_for(&self, ev: &Evidence) -> Advice {
        let restart = "затем перезапустите Antigravity: уже открытые соединения остаются на старом маршруте";
        let general = |c: &Option<String>| match (c, self.vpn_default) {
            (Some(c), true) => format!(
                "Общий выход в интернет по данным Cloudflare — {}, через VPN на этом компьютере.",
                country_text(c)
            ),
            (Some(c), false) => format!(
                "Общий выход в интернет по данным Cloudflare — {}. VPN на этом компьютере не \
                 найден: трафик заворачивает роутер или другое устройство в сети.",
                country_text(c)
            ),
            (None, _) => "Общий выход в интернет определить не удалось.".to_string(),
        };
        let separate = "Домены Antigravity и Gemini роутер может направлять отдельно от остального \
                        интернета, и тогда их адрес выхода другой.";
        let detected = ev
            .detected
            .as_ref()
            .map(|c| format!(" Google сам определил регион: {}.", country_text(c)))
            .unwrap_or_default();
        match self.verdict() {
            Verdict::Ipv6Bypass { iface, confirmed } => Advice {
                ok: false,
                title: "IPv6 идёт мимо VPN".into(),
                detail: format!(
                    "{} Google видит ваш настоящий регион. В AmneziaWG укажите \
                     AllowedIPs = 0.0.0.0/0, ::/0 или отключите IPv6 в настройках сети, {restart}.",
                    if confirmed {
                        format!("Antigravity сейчас подключён к Google по IPv6 через {iface}, мимо туннеля.")
                    } else {
                        format!(
                            "IPv4 к Google идёт через VPN, а IPv6 — напрямую через {iface}. \
                             Antigravity выбирает IPv6, когда тот есть."
                        )
                    }
                ),
            },
            Verdict::OutsideTunnel { iface, confirmed } => Advice {
                ok: false,
                title: "Запросы к Google идут мимо VPN".into(),
                detail: format!(
                    "{} через {iface}, а не через туннель. Так бывает при раздельном \
                     туннелировании: режим «Только для выбранных сайтов» или «Для всех, кроме…», \
                     исключение для приложения, список сайтов на роутере. Включите VPN для всех \
                     сайтов или добавьте в список googleapis.com, {restart}.",
                    if confirmed {
                        "Соединения Antigravity с Google идут"
                    } else {
                        "Маршрут к серверам Google идёт"
                    }
                ),
            },
            Verdict::BlockedExit { country, .. } if ev.answered && !ev.refused => Advice {
                ok: true,
                title: "Antigravity работает".into(),
                detail: format!(
                    "Модель Antigravity отвечает. {} {separate}",
                    general(&Some(country))
                ),
            },
            Verdict::BlockedExit {
                family,
                country,
                other,
            } => {
                let place = country_text(&country);
                let mut detail = if self.vpn_default {
                    format!(
                        "По {} общий выход в интернет (по данным Cloudflare) — {place}, а там \
                         Google недоступен. Выберите сервер VPN в другой стране, {restart}.",
                        family.label()
                    )
                } else {
                    format!(
                        "VPN на этом компьютере не найден, а по {} общий выход в интернет (по \
                         данным Cloudflare) — {place}. Включите VPN. Если VPN настроен на \
                         роутере, трафик к Google в него не попадает.",
                        family.label()
                    )
                };
                if let (Family::V6, Some(other)) = (family, other) {
                    detail.push_str(&format!(
                        " По IPv4 выход — {}, но Antigravity выбирает IPv6: заверните в VPN и IPv6 \
                         (на роутере или ::/0 в AllowedIPs) либо отключите IPv6 в локальной сети.",
                        country_text(&other)
                    ));
                }
                detail.push_str(&detected);
                Advice {
                    ok: false,
                    title: format!("Выход в интернет — {place}"),
                    detail,
                }
            }
            Verdict::NoRoute => Advice {
                ok: false,
                title: "Нет маршрута к серверам Google".into(),
                detail: "Ни по IPv4, ни по IPv6 нет маршрута к cloudcode-pa.googleapis.com. \
                         Проверьте подключение к интернету и VPN."
                    .into(),
            },
            Verdict::Fine { country } if ev.refused => Advice {
                ok: false,
                title: "API Google отдаёт ошибку на ваш адрес".into(),
                detail: format!(
                    "Мимо VPN на этом компьютере ничего не уходит, но API Google отвечает \
                     запросам Antigravity ошибкой «User location is not supported».{detected} {} \
                     {separate} Подключите запросы Antigravity к серверу VPN в другой стране, \
                     {restart}.",
                    general(&country)
                ),
            },
            Verdict::Fine { country } if ev.answered => Advice {
                ok: true,
                title: "Antigravity работает".into(),
                detail: format!("Модель Antigravity отвечает. {} {separate}", general(&country)),
            },
            Verdict::Fine { country } => Advice {
                ok: true,
                title: "Маршрут к Google в порядке".into(),
                detail: format!(
                    "Мимо VPN ничего не уходит. {} Работает ли Antigravity, будет видно после \
                     первого запроса к модели.",
                    general(&country)
                ),
            },
        }
    }

    /// A line per family and one for the live connections: what the card
    /// lists under the verdict and the journal keeps.
    pub fn lines(&self) -> Vec<String> {
        let mut out: Vec<String> = [&self.v4, &self.v6].iter().map(|s| side_line(s)).collect();
        if !self.live.is_empty() {
            let mut groups: Vec<(Family, &str, bool, usize)> = Vec::new();
            for c in &self.live {
                match groups
                    .iter_mut()
                    .find(|g| g.0 == c.family && g.1 == c.iface)
                {
                    Some(g) => g.3 += 1,
                    None => groups.push((c.family, &c.iface, c.tunnel, 1)),
                }
            }
            let parts: Vec<String> = groups
                .iter()
                .map(|(f, iface, tunnel, n)| {
                    format!(
                        "{n} по {} {} {iface}",
                        f.label(),
                        if *tunnel { "через туннель" } else { "напрямую через" }
                    )
                })
                .collect();
            out.push(format!("Соединения Antigravity сейчас: {}", parts.join(", ")));
        }
        out
    }
}

fn side_line(s: &Side) -> String {
    let route = match &s.path {
        Path::NoAddress => "не используется, адресов этого типа нет".to_string(),
        Path::NoRoute => "нет маршрута".to_string(),
        Path::Tunnel(i) => format!("через туннель {i}"),
        Path::Direct(i) => format!("напрямую через {i}"),
    };
    let exit = match (&s.exit, s.exit_elsewhere) {
        (Some(c), false) => format!(", выход в интернет (Cloudflare) — {}", country_text(c)),
        (Some(c), true) => format!(
            ", выход в интернет (Cloudflare) — {}, по другому маршруту",
            country_text(c)
        ),
        (None, _) if s.path.reachable() => ", страну выхода определить не удалось".to_string(),
        (None, _) => String::new(),
    };
    format!("{}: {route}{exit}", s.family.label())
}

/// `loc=NL` out of Cloudflare's trace. `XX` (unknown) and `T1` (Tor) are not
/// countries.
fn parse_trace(body: &str) -> Option<String> {
    body.lines()
        .find_map(|l| l.trim().strip_prefix("loc="))
        .map(|c| c.trim().to_ascii_uppercase())
        .filter(|c| c.len() == 2 && c.bytes().all(|b| b.is_ascii_alphabetic()))
        .filter(|c| c != "XX" && c != "T1")
}

/// The local address the routing table would send a packet to `dest` from.
/// `None` when there is no route - for IPv6, the normal state of a line
/// without it. A UDP `connect` sends nothing.
fn source_toward(dest: IpAddr) -> Option<IpAddr> {
    let bind: SocketAddr = match dest {
        IpAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
        IpAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    let sock = UdpSocket::bind(bind).ok()?;
    sock.connect(SocketAddr::new(dest, 443)).ok()?;
    let local = sock.local_addr().ok()?.ip();
    (!local.is_unspecified()).then_some(local)
}

/// Whether a tunnel holds the default route, and the path toward each of
/// `dests`: the interfaces are read once for all of them.
pub(crate) fn paths_to(dests: &[IpAddr]) -> (bool, Vec<Path>) {
    let net = Net::read();
    (net.vpn_default(), dests.iter().map(|d| net.path_to(*d)).collect())
}

/// Runs the whole check. Blocking: DNS, route lookups, two HTTPS probes and,
/// on macOS and Linux, one `lsof` - seconds, so never on the paint thread.
pub fn run() -> Report {
    let net = Net::read();
    let mut addrs: Vec<IpAddr> = Vec::new();
    for host in GATE_HOSTS {
        if let Ok(found) = (host, 443).to_socket_addrs() {
            for a in found {
                let ip = a.ip().to_canonical();
                if !addrs.contains(&ip) {
                    addrs.push(ip);
                }
            }
        }
    }
    let vpn_default = net.vpn_default();
    let v4 = side(Family::V4, &addrs, &net);
    let v6 = side(Family::V6, &addrs, &net);
    let live = net.live();
    Report {
        vpn_default,
        v4,
        v6,
        live,
    }
}

fn side(family: Family, addrs: &[IpAddr], net: &Net) -> Side {
    let mine: Vec<IpAddr> = addrs
        .iter()
        .filter(|a| Family::of(a) == family)
        .take(ADDRS_PER_FAMILY)
        .copied()
        .collect();
    let path = if mine.is_empty() {
        Path::NoAddress
    } else {
        mine.iter()
            .map(|a| net.path_to(*a))
            .max_by_key(Path::rank)
            .unwrap_or(Path::NoRoute)
    };
    let (exit, exit_elsewhere) = if path.reachable() {
        probe_exit(family, &path, net)
    } else {
        (None, false)
    };
    Side {
        family,
        path,
        exit,
        exit_elsewhere,
    }
}

/// The exit country over `family` only.
fn probe_exit(family: Family, google: &Path, net: &Net) -> (Option<String>, bool) {
    let Ok(found) = (TRACE_HOST, 443).to_socket_addrs() else {
        return (None, false);
    };
    let addrs: Vec<SocketAddr> = found
        .map(|a| SocketAddr::new(a.ip().to_canonical(), a.port()))
        .filter(|a| Family::of(&a.ip()) == family)
        .take(2)
        .collect();
    for addr in addrs {
        let elsewhere = net.path_to(addr.ip()) != *google;
        if let Ok((200, body)) =
            crate::update::get_text_at(addr, TRACE_HOST, TRACE_PATH, PROBE_TIMEOUT, 16 * 1024)
        {
            if let Some(country) = parse_trace(&body) {
                return (Some(country), elsewhere);
            }
        }
    }
    (None, false)
}

/// The machine's interfaces, read once per check.
#[cfg(not(target_os = "windows"))]
struct Net {
    ifaces: Vec<crate::netif::Iface>,
}

#[cfg(not(target_os = "windows"))]
impl Net {
    fn read() -> Net {
        Net {
            ifaces: crate::netif::interfaces(),
        }
    }

    fn vpn_default(&self) -> bool {
        matches!(self.path_to(DEFAULT_PROBE_V4.into()), Path::Tunnel(_))
            || matches!(self.path_to(DEFAULT_PROBE_V6.into()), Path::Tunnel(_))
    }

    fn path_to(&self, dest: IpAddr) -> Path {
        match source_toward(dest) {
            Some(src) => self.classify(src),
            None => Path::NoRoute,
        }
    }

    fn classify(&self, src: IpAddr) -> Path {
        match crate::netif::owner_of_ip(src.to_canonical(), &self.ifaces) {
            Some(i) if crate::netif::is_tunnel(i) => Path::Tunnel(i.name.clone()),
            Some(i) => Path::Direct(i.name.clone()),
            None => Path::Direct("неизвестный интерфейс".into()),
        }
    }

    /// The language server's established connections to port 443, by family
    /// and interface. `lsof` only shows a user their own processes, which is
    /// all this needs; without it the list is empty and the route lookups
    /// stand alone.
    fn live(&self) -> Vec<Conn> {
        let Some(lsof) = ["/usr/sbin/lsof", "/usr/bin/lsof", "/bin/lsof"]
            .into_iter()
            .find(|p| std::path::Path::new(p).exists())
        else {
            return Vec::new();
        };
        let Ok(out) = std::process::Command::new(lsof)
            .args([
                "-nP",
                "-a",
                "-iTCP",
                "-sTCP:ESTABLISHED",
                "-c",
                "language_server",
                "-c",
                "agy",
                "-F",
                "n",
            ])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
        else {
            return Vec::new();
        };
        parse_lsof(&String::from_utf8_lossy(&out.stdout))
            .into_iter()
            .take(32)
            .map(|local| {
                let path = self.classify(local);
                Conn {
                    family: Family::of(&local),
                    tunnel: matches!(path, Path::Tunnel(_)),
                    iface: match path {
                        Path::Tunnel(i) | Path::Direct(i) => i,
                        _ => String::new(),
                    },
                }
            })
            .collect()
    }
}

/// Local addresses of the `n` fields of `lsof -F n` whose remote port is 443:
/// `n192.0.2.2:50123->142.250.1.1:443`, `n[2001:db8::2]:50123->[2a00:1450::1]:443`.
#[cfg_attr(target_os = "windows", allow(dead_code))]
fn parse_lsof(text: &str) -> Vec<IpAddr> {
    let split = |s: &str| -> Option<(IpAddr, u16)> {
        let (host, port) = s.rsplit_once(':')?;
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let host = host.split('%').next()?;
        Some((host.parse().ok()?, port.parse().ok()?))
    };
    text.lines()
        .filter_map(|l| l.strip_prefix('n'))
        .filter_map(|n| n.split_once("->"))
        .filter_map(|(local, remote)| {
            let (local, _) = split(local)?;
            let (remote, port) = split(remote)?;
            (port == 443 && !remote.is_loopback()).then_some(local)
        })
        .collect()
}

/// Windows: the adapter comes from iphlpapi and "tunnel" means "not the
/// physical adapter that holds the default route" (`egress::detect`, which
/// already tells a WireGuard or TAP adapter from real hardware).
#[cfg(target_os = "windows")]
struct Net {
    isp: Option<u32>,
    vpn: bool,
}

#[cfg(target_os = "windows")]
impl Net {
    fn read() -> Net {
        let e = crate::egress::detect();
        Net {
            isp: e.as_ref().map(|e| e.if_index),
            vpn: e.is_some_and(|e| e.vpn_active),
        }
    }

    fn vpn_default(&self) -> bool {
        self.vpn
    }

    fn path_to(&self, dest: IpAddr) -> Path {
        if source_toward(dest).is_none() {
            return Path::NoRoute;
        }
        #[link(name = "iphlpapi")]
        extern "system" {
            fn GetBestInterfaceEx(dest: *const std::ffi::c_void, index: *mut u32) -> u32;
        }
        let sa = socket2::SockAddr::from(SocketAddr::new(dest, 0));
        let mut idx: u32 = 0;
        // SAFETY: `sa` outlives the call and holds a sockaddr of its family.
        let rc = unsafe { GetBestInterfaceEx(sa.as_ptr() as *const std::ffi::c_void, &mut idx) };
        if rc != 0 || idx == 0 {
            return Path::NoRoute;
        }
        if Some(idx) == self.isp {
            Path::Direct("основной сетевой адаптер".into())
        } else if self.vpn {
            Path::Tunnel(format!("адаптер VPN (интерфейс {idx})"))
        } else {
            Path::Direct(format!("интерфейс {idx}"))
        }
    }

    fn live(&self) -> Vec<Conn> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn side(family: Family, path: Path, exit: Option<&str>) -> Side {
        Side {
            family,
            path,
            exit: exit.map(str::to_string),
            exit_elsewhere: false,
        }
    }

    fn report(vpn: bool, v4: Side, v6: Side, live: Vec<Conn>) -> Report {
        Report {
            vpn_default: vpn,
            v4,
            v6,
            live,
        }
    }

    fn refused() -> Evidence {
        Evidence {
            refused: true,
            ..Evidence::default()
        }
    }

    fn answered() -> Evidence {
        Evidence {
            answered: true,
            ..Evidence::default()
        }
    }

    #[test]
    fn a_working_antigravity_outranks_the_cloudflare_exit() {
        // Measured 2026-12-01: the router sends Google via KZ and Antigravity
        // via NL, so Cloudflare sees KZ while the model answers.
        let r = report(
            false,
            side(Family::V4, direct("en0"), Some("KZ")),
            side(Family::V6, Path::NoRoute, None),
            vec![],
        );
        let a = r.advice_for(&answered());
        assert!(a.ok);
        assert_eq!(a.title, "Antigravity работает");
        assert!(a.detail.contains("Общий выход в интернет по данным Cloudflare — Казахстан (KZ)"));
        assert!(a.detail.contains("отдельно"));
        // A probe exit Google refuses is not an alarm while the model answers.
        let ru = report(
            false,
            side(Family::V4, direct("en0"), Some("RU")),
            side(Family::V6, Path::NoRoute, None),
            vec![],
        );
        assert_eq!(ru.advice_for(&answered()).title, "Antigravity работает");
        assert!(!ru.advice_for(&Evidence::default()).ok);
    }

    #[test]
    fn a_refusal_names_the_region_google_detected() {
        let r = report(
            false,
            side(Family::V4, direct("en0"), Some("KZ")),
            side(Family::V6, Path::NoRoute, None),
            vec![],
        );
        let a = r.advice_for(&Evidence {
            refused: true,
            answered: false,
            detected: Some("RU".into()),
        });
        assert_eq!(a.title, "API Google отдаёт ошибку на ваш адрес");
        assert!(a.detail.contains("Google сам определил регион: Россия (RU)"));
        assert!(a.detail.contains("по данным Cloudflare — Казахстан (KZ)"));
    }

    fn tunnel(n: &str) -> Path {
        Path::Tunnel(n.into())
    }

    fn direct(n: &str) -> Path {
        Path::Direct(n.into())
    }

    #[test]
    fn ipv6_past_a_full_tunnel_is_named_as_such() {
        let r = report(
            true,
            side(Family::V4, tunnel("utun4"), Some("NL")),
            side(Family::V6, direct("en0"), Some("RU")),
            vec![],
        );
        assert_eq!(
            r.verdict(),
            Verdict::Ipv6Bypass {
                iface: "en0".into(),
                confirmed: false
            }
        );
        assert!(r.advice_for(&Evidence::default()).detail.contains("::/0"));
    }

    #[test]
    fn the_clients_own_ipv6_socket_outside_the_tunnel_is_proof() {
        let live = vec![
            Conn {
                family: Family::V4,
                tunnel: true,
                iface: "utun4".into(),
            },
            Conn {
                family: Family::V6,
                tunnel: false,
                iface: "en0".into(),
            },
        ];
        let r = report(
            true,
            side(Family::V4, tunnel("utun4"), Some("NL")),
            side(Family::V6, Path::NoRoute, None),
            live,
        );
        assert_eq!(
            r.verdict(),
            Verdict::Ipv6Bypass {
                iface: "en0".into(),
                confirmed: true
            }
        );
    }

    #[test]
    fn live_connections_inside_the_tunnel_outrank_a_v6_route() {
        // Go fell back to IPv4: the v6 route exists but the client is not on it.
        let live = vec![Conn {
            family: Family::V4,
            tunnel: true,
            iface: "utun4".into(),
        }];
        let r = report(
            true,
            side(Family::V4, tunnel("utun4"), Some("NL")),
            side(Family::V6, direct("en0"), None),
            live,
        );
        assert_eq!(
            r.verdict(),
            Verdict::Fine {
                country: Some("NL".into())
            }
        );
    }

    #[test]
    fn a_per_app_exclusion_shows_in_live_connections() {
        let live = vec![Conn {
            family: Family::V4,
            tunnel: false,
            iface: "en0".into(),
        }];
        let r = report(
            true,
            side(Family::V4, tunnel("utun4"), Some("NL")),
            side(Family::V6, Path::NoAddress, None),
            live,
        );
        assert_eq!(
            r.verdict(),
            Verdict::OutsideTunnel {
                iface: "en0".into(),
                confirmed: true
            }
        );
    }

    #[test]
    fn a_site_list_that_skips_google_is_seen_through_the_probe() {
        // No full tunnel; the probe went through one and Google did not.
        let mut v4 = side(Family::V4, direct("en0"), Some("NL"));
        v4.exit_elsewhere = true;
        let r = report(false, v4, side(Family::V6, Path::NoRoute, None), vec![]);
        assert!(matches!(r.verdict(), Verdict::OutsideTunnel { confirmed: false, .. }));
    }

    #[test]
    fn a_router_vpn_that_leaves_ipv6_out_is_caught_by_the_exit() {
        let r = report(
            false,
            side(Family::V4, direct("en0"), Some("NL")),
            side(Family::V6, direct("en0"), Some("RU")),
            vec![],
        );
        assert_eq!(
            r.verdict(),
            Verdict::BlockedExit {
                family: Family::V6,
                country: "RU".into(),
                other: Some("NL".into())
            }
        );
        let a = r.advice_for(&Evidence::default());
        assert!(!a.ok);
        assert!(a.title.contains("Россия (RU)"));
        assert!(a.detail.contains("Нидерланды (NL)"));
    }

    #[test]
    fn a_hong_kong_server_is_a_blocked_exit() {
        let r = report(
            true,
            side(Family::V4, tunnel("utun4"), Some("HK")),
            side(Family::V6, Path::NoRoute, None),
            vec![],
        );
        assert!(matches!(r.verdict(), Verdict::BlockedExit { family: Family::V4, .. }));
    }

    #[test]
    fn a_router_vpn_with_a_permitted_exit_is_fine() {
        // Measured on the dev Mac 2026-12-01: MikroTik tunnel, exit KZ, no IPv6.
        let r = report(
            false,
            side(Family::V4, direct("en0"), Some("KZ")),
            side(Family::V6, Path::NoRoute, None),
            vec![],
        );
        assert_eq!(
            r.verdict(),
            Verdict::Fine {
                country: Some("KZ".into())
            }
        );
        let a = r.advice_for(&Evidence::default());
        assert!(a.ok);
        assert!(a.detail.contains("Казахстан (KZ)"));
        assert!(a.detail.contains("роутер"));
    }

    #[test]
    fn a_clean_route_under_live_refusals_blames_the_address() {
        // Measured 2026-12-01: MikroTik tunnel to Almaty, every request refused,
        // the same Mac answered at once through AmneziaWG to the UK.
        let r = report(
            false,
            side(Family::V4, direct("en0"), Some("KZ")),
            side(Family::V6, Path::NoRoute, None),
            vec![],
        );
        assert!(r.advice_for(&Evidence::default()).ok);
        let a = r.advice_for(&refused());
        assert!(!a.ok);
        assert_eq!(a.title, "API Google отдаёт ошибку на ваш адрес");
        assert!(a.detail.contains("Казахстан (KZ)"));
        assert!(a.detail.contains("в другой стране"));
        // A route that is itself wrong keeps its own verdict under refusals.
        let leak = report(
            true,
            side(Family::V4, tunnel("utun4"), Some("GB")),
            side(Family::V6, direct("en0"), Some("RU")),
            vec![],
        );
        assert_eq!(leak.advice_for(&refused()).title, "IPv6 идёт мимо VPN");
    }

    #[test]
    fn no_route_either_way() {
        let r = report(
            false,
            side(Family::V4, Path::NoRoute, None),
            side(Family::V6, Path::NoAddress, None),
            vec![],
        );
        assert_eq!(r.verdict(), Verdict::NoRoute);
    }

    #[test]
    fn one_address_outside_the_tunnel_decides_the_family() {
        let mut paths = [tunnel("utun4"), direct("en0"), Path::NoRoute];
        paths.sort_by_key(Path::rank);
        assert_eq!(paths.last(), Some(&direct("en0")));
    }

    #[test]
    fn mapped_addresses_count_as_ipv4() {
        let mapped: IpAddr = "::ffff:104.16.124.96".parse().unwrap();
        assert_eq!(Family::of(&mapped), Family::V4);
        assert_eq!(Family::of(&"2a00:1450::1".parse().unwrap()), Family::V6);
    }

    #[test]
    fn the_trace_country_is_read() {
        assert_eq!(
            parse_trace("fl=1\nip=192.0.2.1\nloc=kz\ntls=TLSv1.3\n"),
            Some("KZ".into())
        );
        assert_eq!(parse_trace("loc=XX\n"), None);
        assert_eq!(parse_trace("loc=T1\n"), None);
        assert_eq!(parse_trace("ip=192.0.2.1\n"), None);
    }

    #[test]
    fn lsof_fields_give_local_addresses_of_https_connections() {
        let text = "p3155\nf12\nn192.168.88.138:50123->172.217.119.4:443\n\
f13\nn[2001:db8::2]:50124->[2a00:1450:4001::5]:443\n\
f14\nn127.0.0.1:50125->127.0.0.1:443\n\
f15\nn192.168.88.138:50126->142.250.1.1:5228\n";
        assert_eq!(
            parse_lsof(text),
            vec![
                "192.168.88.138".parse::<IpAddr>().unwrap(),
                "2001:db8::2".parse::<IpAddr>().unwrap()
            ]
        );
    }

    #[test]
    fn lines_list_each_family_and_the_live_sockets() {
        let r = report(
            true,
            side(Family::V4, tunnel("utun4"), Some("NL")),
            side(Family::V6, Path::NoRoute, None),
            vec![
                Conn {
                    family: Family::V4,
                    tunnel: true,
                    iface: "utun4".into(),
                },
                Conn {
                    family: Family::V4,
                    tunnel: true,
                    iface: "utun4".into(),
                },
            ],
        );
        assert_eq!(
            r.lines(),
            vec![
                "IPv4: через туннель utun4, выход в интернет (Cloudflare) — Нидерланды (NL)",
                "IPv6: нет маршрута",
                "Соединения Antigravity сейчас: 2 по IPv4 через туннель utun4",
            ]
        );
    }

    /// Live: what this machine says. `cargo test route_check_live -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a live network"]
    fn route_check_live() {
        let r = run();
        println!("{r:#?}");
        for l in r.lines() {
            println!("{l}");
        }
        println!("{:#?}", r.advice_for(&Evidence::default()));
    }
}
