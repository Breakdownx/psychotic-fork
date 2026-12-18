//! `--export-domains xray|sing-box|amnezia [file]`: the AI services' domains as a routing
//! rule, so a VPN can carry that traffic and leave the rest direct.
//!
//! Prints (or writes) text and nothing else: no network setting is touched - the
//! VPN is the user's own. The list is a hand-kept subset of v2fly's
//! domain-list-community (`category-ai-!cn`, MIT, read 2026-12-03). Hosts that are
//! not AI's alone (`accounts.google.com`, `www.googleapis.com`, shared storage and
//! telemetry) are left out on purpose: they would pull other traffic with them.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

pub const FLAG: &str = "--export-domains";
const LOGIN_FLAG: &str = "--with-login";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Xray,
    SingBox,
    Amnezia,
}

/// The outbound the Xray rule names; the user's configuration has its own.
const OUTBOUND: &str = "proxy";

/// Each entry covers the domain and everything under it.
const DOMAINS: &[&str] = &[
    // Antigravity, Gemini Code Assist
    "antigravity.google",
    "antigravity-unleash.goog",
    "antigravity.googleapis.com",
    "antigravity-pa.googleapis.com",
    "aicode.googleapis.com",
    "aida.googleapis.com",
    "cloudaicompanion.googleapis.com",
    "cloudcode-pa.googleapis.com",
    "daily-cloudcode-pa.googleapis.com",
    // Gemini, AI Studio, NotebookLM and the rest of Google's
    "ai.google.dev",
    "ai.studio",
    "aisandbox-pa.googleapis.com",
    "aistudio.google.com",
    "alkalicore-pa.clients6.google.com",
    "alkalimakersuite-pa.clients6.google.com",
    "bard.google.com",
    "deepmind.com",
    "deepmind.google",
    "flow.google",
    "flow.google.com",
    "gemini.google",
    "gemini.google.com",
    "gemini.gstatic.com",
    "geminiweb-pa.clients.google.com",
    "geminiweb-pa.clients6.google.com",
    "geller-pa.googleapis.com",
    "generativeai.google",
    "generativelanguage.googleapis.com",
    "jules.google",
    "jules.google.com",
    "labs.google",
    "labs.google.com",
    "labstailwind.pa.googleapis.com",
    "makersuite.google.com",
    "notebook.google",
    "notebook.google.com",
    "notebooklm-pa.googleapis.com",
    "notebooklm.google",
    "notebooklm.google.com",
    "notebooklm.googleapis.com",
    "opal.google",
    "opal.google.com",
    "proactivebackend-pa.googleapis.com",
    "robinfrontend-pa.googleapis.com",
    "stitch.withgoogle.com",
    "webchannel-alkalimakersuite-pa.clients6.google.com",
    // OpenAI
    "chat.com",
    "chatgpt.com",
    "oaistatic.com",
    "oaiusercontent.com",
    "openai.com",
    "sora.com",
    // Anthropic
    "anthropic.com",
    "claude.ai",
    "claude.com",
    "claudeusercontent.com",
    // Others
    "ai.meta.com",
    "cerebras.ai",
    "codeium.com",
    "cohere.ai",
    "cohere.com",
    "copilot.microsoft.com",
    "cursor-cdn.com",
    "cursor.com",
    "cursor.sh",
    "cursorapi.com",
    "elevenlabs.io",
    "githubcopilot.com",
    "grok.com",
    "groq.com",
    "hf.co",
    "huggingface.co",
    "jetbrains.ai",
    "manus.im",
    "meta.ai",
    "midjourney.com",
    "mistral.ai",
    "openrouter.ai",
    "perplexity.ai",
    "perplexity.com",
    "poe.com",
    "pplx.ai",
    "windsurf.com",
    "x.ai",
];

/// Sign-in pages and the check in front of them. Not AI's alone, so only on
/// request: Google's two carry every Google sign-in, Cloudflare's other sites.
const LOGIN: &[&str] = &[
    "accounts.google.com",
    "oauth2.googleapis.com",
    "challenges.cloudflare.com",
];

/// AmneziaVPN resolves each name it is given and knows nothing of subdomains, so
/// the hosts the services really use are named for it.
const AMNEZIA_HOSTS: &[&str] = &[
    "api.anthropic.com",
    "api.mistral.ai",
    "api.openai.com",
    "api.x.ai",
    "api2.cursor.sh",
    "auth.openai.com",
    "cdn.oaistatic.com",
    "chat.mistral.ai",
    "console.anthropic.com",
    "files.oaiusercontent.com",
    "platform.claude.com",
    "platform.openai.com",
    "www.perplexity.ai",
];

fn domains(login: bool) -> Vec<&'static str> {
    let login = if login { LOGIN } else { &[] };
    DOMAINS.iter().chain(login).copied().collect()
}

/// One element for `routing.rules` of an Xray configuration.
fn xray(login: bool) -> Value {
    let list: Vec<String> = domains(login).iter().map(|d| format!("domain:{d}")).collect();
    json!({ "type": "field", "domain": list, "outboundTag": OUTBOUND })
}

/// A rule-set in sing-box's source format. Version 2 is sing-box 1.10 and later.
fn sing_box(login: bool) -> Value {
    json!({ "version": 2, "rules": [{ "domain_suffix": domains(login) }] })
}

/// AmneziaVPN's site list, as its split tunneling page imports it.
fn amnezia(login: bool) -> Value {
    let mut hosts = domains(login);
    hosts.extend(AMNEZIA_HOSTS);
    hosts.iter().map(|h| json!({ "hostname": h, "ip": "" })).collect()
}

impl Format {
    pub const ALL: [Format; 3] = [Self::Xray, Self::SingBox, Self::Amnezia];

    fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "xray" => Some(Self::Xray),
            "sing-box" | "singbox" => Some(Self::SingBox),
            "amnezia" | "amneziavpn" => Some(Self::Amnezia),
            _ => None,
        }
    }

    /// What the window saves it as. `None`: a fragment to paste, not a file.
    pub fn file_name(self) -> Option<&'static str> {
        match self {
            Self::Xray => None,
            Self::SingBox => Some("ai-domains-sing-box.json"),
            Self::Amnezia => Some("ai-domains-amnezia.json"),
        }
    }
}

pub fn export(format: Format, login: bool) -> String {
    match format {
        Format::Xray => format!("{:#}\n", xray(login)),
        Format::SingBox => format!("{:#}\n", sing_box(login)),
        Format::Amnezia => format!("{:#}\n", amnezia(login)),
    }
}

/// Never over an existing file: it may be the user's own configuration.
fn write_new(path: &Path, text: &str) -> std::io::Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(text.as_bytes())
}

/// Writes `name` into `dir`, as `name (2)` and so on when it is taken.
pub fn save_in(dir: &Path, name: &str, text: &str) -> std::io::Result<PathBuf> {
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, "txt"));
    for n in 1..100 {
        let path = match n {
            1 => dir.join(name),
            n => dir.join(format!("{stem} ({n}).{ext}")),
        };
        match write_new(&path, text) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

/// The exit code when the flag was given: 0 done, 1 not written, 2 wrong usage.
pub fn handle_cli_flag() -> Option<i32> {
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    let at = args.iter().position(|a| a == FLAG)?;
    args.drain(..=at);
    let login = args.iter().any(|a| a == LOGIN_FLAG);
    args.retain(|a| a != LOGIN_FLAG);
    let format = args.first().and_then(|a| a.to_str()).unwrap_or_default();
    let Some(text) = Format::parse(format).map(|f| export(f, login)) else {
        let _ = writeln!(
            std::io::stderr(),
            "Использование: {FLAG} xray|sing-box|amnezia [файл] [{LOGIN_FLAG}]"
        );
        return Some(2);
    };
    let Some(path) = args.get(1) else {
        // A closed pipe is the reader's choice, not an error.
        let _ = std::io::stdout().write_all(text.as_bytes());
        return Some(0);
    };
    Some(match write_new(Path::new(path), &text) {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "Не записать {}: {e}", path.to_string_lossy());
            1
        }
    })
}

/// When the advice below was checked against its source. Filtering changes by the
/// month, so the window always shows this date beside it.
pub const ADVICE_AS_OF: &str = "ноябрь 2026";
pub const ADVICE_SOURCE: &str = "https://te-st.org/2026/11/30/2602vpn/";

/// Heading and text. Only what the source reports; where it is unsure, so is this.
pub const ADVICE: &[(&str, &str)] = &[
    (
        "Есть два разных ограничения",
        "Большинство нейросетей сами не обслуживают Россию: здесь помогает страна выхода. \
         ТСПУ мешает самому VPN-соединению: здесь важны протокол, сервер и оператор. \
         Список доменов решает только первое.",
    ),
    (
        "WireGuard, OpenVPN и Shadowsocks без маскировки",
        "В лабораторной модели фильтра обрываются на первом пакете. Рассчитывать на них не стоит.",
    ),
    (
        "AmneziaWG, VLESS с Reality или XHTTP",
        "Работают не у всех и не всегда. По данным одного VPN-сервиса за 27 октября – 2 ноября, \
         удачны 71% подключений XHTTP, 63% AmneziaWG и 59% Reality. Ключи из открытых \
         бесплатных списков почти не работают.",
    ),
    (
        "Подключается, но зависает на первых килобайтах",
        "Так ТСПУ ограничивает TCP к сетям крупных зарубежных хостингов: Hetzner, OVH, \
         DigitalOcean, Vultr, Scaleway. Смена протокола поверх TCP в замерах не помогала. \
         Нужен сервер в другой сети.",
    ),
    (
        "Дома работает, с телефона нет (или наоборот)",
        "Мобильные и домашние сети фильтруют по-разному. Проверяйте каждую отдельно.",
    ),
    (
        "Мобильный интернет по белым спискам",
        "Если оператор пропускает только разрешённые адреса, VPN-сервер вне списка недоступен \
         с любым протоколом. Используйте Wi-Fi или проводной интернет.",
    ),
    (
        "Держите запасной вариант",
        "Лучше два подключения с разными протоколами на разных серверах: по данным Amnezia, \
         на одном IP-адресе их блокировали вместе.",
    ),
    (
        "VPN работает, а нейросеть отказывает",
        "Проверьте страну выхода кнопкой «Проверить маршрут к Google». Направьте DNS-запросы \
         для этих доменов через VPN и проверьте, что IPv6 не идёт мимо него. Сервисы \
         могут блокировать аккаунты за вход из неподдерживаемой страны.",
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_holds_plain_domains_without_repeats_or_shared_hosts() {
        let mut seen = std::collections::HashSet::new();
        for d in DOMAINS {
            assert!(seen.insert(d), "repeated: {d}");
            assert!(d.contains('.') && !d.starts_with('.') && !d.ends_with('.'), "{d}");
            assert!(
                d.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || ".-".contains(c)),
                "{d}"
            );
        }
        // A suffix this wide would send all of Google through the VPN.
        for wide in ["google.com", "googleapis.com", "gstatic.com", "accounts.google.com"] {
            assert!(!DOMAINS.contains(&wide), "{wide}");
        }
    }

    #[test]
    fn every_format_carries_the_whole_list() {
        let x: Value = serde_json::from_str(&export(Format::Xray, false)).unwrap();
        assert_eq!(x["domain"].as_array().unwrap().len(), DOMAINS.len());
        assert_eq!(x["domain"][0], format!("domain:{}", DOMAINS[0]));
        assert_eq!(x["outboundTag"], OUTBOUND);
        let s: Value = serde_json::from_str(&export(Format::SingBox, false)).unwrap();
        assert_eq!(s["version"], 2);
        assert_eq!(s["rules"][0]["domain_suffix"].as_array().unwrap().len(), DOMAINS.len());
        let a: Value = serde_json::from_str(&export(Format::Amnezia, false)).unwrap();
        let a = a.as_array().unwrap();
        assert_eq!(a.len(), DOMAINS.len() + AMNEZIA_HOSTS.len());
        assert!(a.iter().all(|e| e["hostname"].is_string() && e["ip"] == ""));
        // A host under no listed domain would be routed by AmneziaVPN alone.
        for h in AMNEZIA_HOSTS {
            assert!(DOMAINS.iter().any(|d| h.ends_with(&format!(".{d}"))), "{h}");
        }
    }

    #[test]
    fn sign_in_hosts_are_added_only_on_request() {
        for f in Format::ALL {
            assert!(!export(f, false).contains("accounts.google.com"), "{f:?}");
            assert!(export(f, true).contains("accounts.google.com"), "{f:?}");
        }
        assert_eq!(Format::parse("Sing-Box"), Some(Format::SingBox));
        assert_eq!(Format::parse("amnezia"), Some(Format::Amnezia));
        assert_eq!(Format::parse("wireguard"), None);
    }

    #[test]
    fn saving_never_replaces_a_file() {
        let dir = std::env::temp_dir().join(format!("ag_ai_domains_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = save_in(&dir, "a.json", "1").unwrap();
        let second = save_in(&dir, "a.json", "2").unwrap();
        assert_eq!(second.file_name().unwrap(), "a (2).json");
        assert_eq!(std::fs::read_to_string(first).unwrap(), "1");
        assert_eq!(std::fs::read_to_string(second).unwrap(), "2");
        std::fs::remove_dir_all(&dir).ok();
    }
}
