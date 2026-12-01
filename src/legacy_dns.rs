//! What builds with the Windows DNS bypass left behind: NRPT rules under our
//! tags, a block in the hosts file, host routes pinned to the physical adapter,
//! the IPv4 precedence those builds raised, the «AG Unlocker DNS» logon task with
//! its relay process, and the relay's files next to the settings. Only
//! recognised and removed here; nothing sets any of it up any more.
//!
//! The rules are the part that matters. They name the relay (`127.0.0.53`) as
//! the nameserver for the Google hosts Antigravity talks to, so a machine that
//! keeps them after the relay is gone cannot resolve those hosts at all.

#![cfg_attr(not(target_os = "windows"), allow(dead_code))]

/// The flag the old logon task starts the relay with. A task left behind may
/// still start this build with it; it then runs the watchdog the relay used to
/// carry, so auto-patch keeps working until the cleanup runs.
pub const RELAY_FLAG: &str = "--dns-forwarder";

/// The relay's logon task.
pub const TASK_NAME: &str = "AG Unlocker DNS";

/// Comments the NRPT rules were tagged with, newest first.
const NRPT_TAGS: &[&str] = &["AG_UNLOCKER_NRPT_V2", "AG_UNLOCKER_NRPT"];

const HOSTS_BEGIN: &str = "# AG_UNLOCKER_HOSTS_BEGIN";
const HOSTS_END: &str = "# AG_UNLOCKER_HOSTS_END";

/// Host routes an even older build pinned to the physical adapter. The
/// persistent ones outlive the tool.
const PINNED_PREFIXES: &[&str] = &[
    "111.88.96.50/32",
    "111.88.96.51/32",
    "2a00:ab00:1233:26::50/128",
    "2a00:ab00:1233:26::51/128",
];

/// The relay's files in the per-user data folder: its log, the generation it
/// stamped, and the heartbeat the window used to read.
const RELAY_FILES: &[&str] = &["forwarder.log", "relay.version", "gate.json"];

/// The hosts file without our block. Everything outside the markers is kept
/// byte for byte - the file belongs to the system and other tools write to it.
/// An unterminated block (a truncated write, a hand edit) is dropped to the end
/// of the file, which still leaves a valid file.
fn without_hosts_block(existing: &str) -> String {
    let mut kept = String::with_capacity(existing.len());
    let mut inside = false;
    for line in existing.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with(HOSTS_BEGIN) {
            inside = true;
            continue;
        }
        if inside {
            if trimmed.starts_with(HOSTS_END) {
                inside = false;
            }
            continue;
        }
        kept.push_str(line);
    }
    kept
}

#[cfg(target_os = "windows")]
fn hosts_path() -> std::path::PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    std::path::PathBuf::from(root).join(r"System32\drivers\etc\hosts")
}

#[cfg(target_os = "windows")]
fn ps_list(items: &[&str]) -> String {
    items
        .iter()
        .map(|s| format!("'{s}'"))
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(target_os = "windows")]
fn task_registered() -> bool {
    let tasks = std::path::PathBuf::from(
        std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()),
    )
    .join(r"System32\Tasks")
    .join(TASK_NAME);
    if tasks.exists() {
        return true;
    }
    let mut cmd = std::process::Command::new("schtasks");
    cmd.args(["/Query", "/TN", TASK_NAME]);
    crate::utils::bounded_output(
        crate::utils::no_window(&mut cmd),
        std::time::Duration::from_secs(15),
    )
    .is_some_and(|o| o.status.success())
}

#[cfg(target_os = "windows")]
fn nrpt_rules_present() -> bool {
    let script = format!(
        "@(Get-DnsClientNrptRule -ErrorAction SilentlyContinue | \
           Where-Object {{ $_.Comment -in @({}) }}).Count",
        ps_list(NRPT_TAGS)
    );
    crate::utils::powershell(&script).is_some_and(|o| {
        String::from_utf8_lossy(&o.stdout)
            .trim()
            .parse::<u32>()
            .is_ok_and(|n| n > 0)
    })
}

/// Whether anything of the bypass is still on this machine. Readable without
/// administrator rights, so an unelevated window can say what is left.
#[cfg(target_os = "windows")]
pub fn present() -> bool {
    let hosts = std::fs::read_to_string(hosts_path()).unwrap_or_default();
    task_registered() || without_hosts_block(&hosts) != hosts || nrpt_rules_present()
}

/// Nothing to find outside Windows: the bypass was never ported.
#[cfg(not(target_os = "windows"))]
pub fn present() -> bool {
    false
}

/// Takes everything out, each part judged on its own (I45): one failure does not
/// stop the rest. Needs administrator rights - the rules, the hosts file and the
/// routes are machine-wide.
///
/// The rules go first: a machine with the rules and no relay cannot resolve the
/// Google hosts, so they must not outlive the relay even for a moment.
#[cfg(target_os = "windows")]
pub fn remove() -> Result<(), String> {
    let mut errors: Vec<String> = Vec::new();

    let script = format!(
        "$ErrorActionPreference='Stop'; $fail=@(); \
         try {{ Get-DnsClientNrptRule | Where-Object {{$_.Comment -in @({tags})}} | \
           Remove-DnsClientNrptRule -Force }} catch {{ $fail += $_.Exception.Message }}; \
         try {{ \
           $p=Get-NetPrefixPolicy | Where-Object {{$_.Prefix -eq '::ffff:0:0/96'}}; \
           if ($p.Precedence -eq 46) {{ \
             netsh interface ipv6 set prefixpolicy ::ffff:0:0/96 35 4 | Out-Null; \
             if ($LASTEXITCODE -ne 0) {{ throw 'Не восстановлен приоритет IPv4' }} \
           }} \
         }} catch {{ $fail += $_.Exception.Message }}; \
         foreach ($store in @('ActiveStore','PersistentStore')) {{ \
           try {{ Get-NetRoute -PolicyStore $store -ErrorAction SilentlyContinue | \
               Where-Object {{$_.DestinationPrefix -in @({routes})}} | \
               Remove-NetRoute -Confirm:$false }} \
           catch {{ $fail += $_.Exception.Message }} \
         }}; \
         try {{ \
           $t=Get-ScheduledTask | Where-Object {{$_.TaskName -eq '{task}' -and $_.TaskPath -eq '\\'}}; \
           if ($t) {{ $t | Stop-ScheduledTask; $t | Unregister-ScheduledTask -Confirm:$false }} \
         }} catch {{ $fail += $_.Exception.Message }}; \
         try {{ \
           foreach ($w in @(Get-CimInstance Win32_Process -Filter \"Name='ag_dns.exe'\" | \
               Where-Object {{ $_.CommandLine -like '*{flag}*' }})) {{ \
             Stop-Process -Id $w.ProcessId -Force -ErrorAction SilentlyContinue }} \
         }} catch {{ $fail += $_.Exception.Message }}; \
         try {{ Clear-DnsClientCache }} catch {{ $fail += $_.Exception.Message }}; \
         if ($fail.Count) {{ [Console]::Error.WriteLine(($fail -join '; ')); exit 1 }}",
        tags = ps_list(NRPT_TAGS),
        routes = ps_list(PINNED_PREFIXES),
        task = TASK_NAME,
        flag = RELAY_FLAG,
    );
    match crate::utils::powershell(&script) {
        Some(out) if out.status.success() => {}
        Some(out) => errors.push(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        None => errors.push("PowerShell не ответил вовремя".into()),
    }

    let path = hosts_path();
    match std::fs::read_to_string(&path) {
        Ok(existing) => {
            let cleaned = without_hosts_block(&existing);
            if cleaned != existing {
                if let Err(e) = std::fs::write(&path, cleaned) {
                    errors.push(format!("hosts: {e}"));
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => errors.push(format!("hosts: {e}")),
    }

    remove_relay_files();

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

#[cfg(not(target_os = "windows"))]
pub fn remove() -> Result<(), String> {
    Ok(())
}

/// The relay's own files. Best-effort: nothing reads them any more, and a file
/// that will not go away harms nobody.
pub fn remove_relay_files() {
    let dir = crate::utils::data_dir();
    if dir.as_os_str().is_empty() {
        return;
    }
    for name in RELAY_FILES {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_hosts_lines_survive_untouched() {
        let original = "127.0.0.1 localhost\r\n# a comment\r\n10.0.0.1 intranet\r\n";
        let with_block = format!(
            "{original}{HOSTS_BEGIN} canary token\r\n87.228.47.204 cloudcode-pa.googleapis.com\r\n{HOSTS_END}\r\n"
        );
        assert_eq!(without_hosts_block(&with_block), original);
        assert_eq!(without_hosts_block(original), original, "nothing of ours: unchanged");
    }

    #[test]
    fn an_unterminated_hosts_block_does_not_eat_lines_before_it() {
        let broken = format!("127.0.0.1 localhost\r\n{HOSTS_BEGIN} x\r\n1.2.3.4 stray\r\n");
        assert_eq!(without_hosts_block(&broken), "127.0.0.1 localhost\r\n");
    }

    #[test]
    fn the_old_task_is_named_as_the_relay_registered_it() {
        assert_eq!(TASK_NAME, "AG Unlocker DNS");
        assert_eq!(RELAY_FLAG, "--dns-forwarder");
    }
}
