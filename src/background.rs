// Keeping the auto-patch watchdog alive across reboots.
//
// Windows: a logon-triggered scheduled task running a copy of this exe from
// `%ProgramData%`. macOS: a launchd user agent. Linux: a systemd user unit. The
// unix half also still recognises and removes the HTTP proxy service older
// builds installed.

/// Hidden flag that runs ONLY the update watchdog - no network, no window.
/// Handled before any UI.
pub const WATCHDOG_FLAG: &str = "--watchdog";

#[cfg(target_os = "windows")]
pub use windows_impl::*;

#[cfg(not(target_os = "windows"))]
pub use unix_impl::*;

#[cfg(target_os = "windows")]
mod windows_impl {
    use std::env;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::thread;
    use std::time::Duration;

    use super::WATCHDOG_FLAG;
    use crate::utils::{bounded_output, no_window, powershell};

    // A scheduled task rather than a real service: a Windows service has to
    // implement StartServiceCtrlDispatcher and a control handler or the SCM kills
    // the process after ~30 seconds, which is a protocol to maintain for exactly
    // the same result. A logon-triggered task is a plain background process, and
    // enable/disable is one cmdlet each.
    //
    // Registered through the ScheduledTasks cmdlets, not schtasks.exe: the
    // defaults of the latter are wrong here in two ways that only surface on a
    // laptop weeks later - a task is stopped when the machine goes on battery, and
    // it is killed after a 72-hour execution limit. Both are switched off below.
    //
    // It also restarts on failure: the exe is compiled with `panic = "abort"`, so
    // a restart policy is the only backstop for a crash.

    const WATCHDOG_TASK_NAME: &str = "AG Unlocker Watchdog";
    /// The name the copy has had since the DNS relay was its first job. Kept: a
    /// registered watchdog task and the Desktop launch guard both point at it.
    const EXE_NAME: &str = "ag_dns.exe";

    /// ProgramData, **not** LOCALAPPDATA. Measured on a real machine: a scheduled
    /// task launching anything out of `%LOCALAPPDATA%` fails with 0x80070002, and a
    /// stock `ping.exe` copied there fails identically - it is an anti-persistence
    /// heuristic (a task autostarting an exe from AppData is the classic malware
    /// shape), not something about our binary. The same probe from ProgramData and
    /// Program Files starts cleanly.
    pub fn install_dir() -> PathBuf {
        PathBuf::from(env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".to_string()))
            .join("AGUnlocker")
    }

    pub fn installed_exe() -> PathBuf {
        install_dir().join(EXE_NAME)
    }

    /// Limit for the small helpers here (`tasklist`, `taskkill`). Short, because
    /// they answer in milliseconds when they answer at all - and this runs on the
    /// path a user is watching.
    const HELPER_LIMIT: Duration = Duration::from_secs(15);

    /// Whether the scheduled task exists, asked of `schtasks.exe` rather than of
    /// PowerShell.
    ///
    /// Same question, same answer, roughly a tenth of the wall clock: starting
    /// PowerShell costs several hundred milliseconds before it reads the first
    /// character of the script, and this is asked on every status refresh.
    /// `schtasks` is a plain Win32 binary shipped with every Windows since XP; it
    /// exits 0 when the task is there and non-zero when it is not, and the task
    /// is registered in the root folder, so the bare name is the whole query.
    fn task_exists(task_name: &str) -> bool {
        // The task's own file first: no process to spawn, so no timeout to
        // misread. A `schtasks` that did not answer in time once read as "no
        // task" (field report, 2.19.1).
        let tasks = PathBuf::from(env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()))
            .join("System32")
            .join("Tasks");
        if tasks.join(task_name).exists() {
            return true;
        }
        let mut cmd = Command::new("schtasks");
        cmd.args(["/Query", "/TN", task_name]);
        bounded_output(no_window(&mut cmd), HELPER_LIMIT).is_some_and(|o| o.status.success())
    }

    /// True when the watchdog's logon task exists.
    pub fn is_watchdog_enabled() -> bool {
        task_exists(WATCHDOG_TASK_NAME)
    }

    fn is_running() -> bool {
        let mut cmd = Command::new("tasklist");
        cmd.args(["/FI", &format!("IMAGENAME eq {}", EXE_NAME), "/NH"]);
        bounded_output(no_window(&mut cmd), HELPER_LIMIT).map_or(false, |o| {
            String::from_utf8_lossy(&o.stdout).contains(EXE_NAME)
        })
    }

    /// Kills the running copy and waits for it to actually let go.
    ///
    /// `taskkill /F` returns once the kill is *requested*, not once the process
    /// has exited and released its image file. Copying over it immediately then
    /// fails with os error 32 - "the file is in use by another process" - which is
    /// what a user upgrading saw instead of an install.
    fn stop_process() {
        let mut cmd = Command::new("taskkill");
        cmd.args(["/F", "/IM", EXE_NAME]);
        bounded_output(no_window(&mut cmd), HELPER_LIMIT);

        for _ in 0..STOP_WAIT_TRIES {
            if !is_running() {
                // Even gone from the task list, the image handle can outlive the
                // process by a moment. Cheaper to pause once than to explain a
                // failed upgrade.
                thread::sleep(STOP_SETTLE);
                return;
            }
            thread::sleep(STOP_SETTLE);
        }
    }

    const STOP_SETTLE: Duration = Duration::from_millis(300);
    const STOP_WAIT_TRIES: usize = 10;

    /// Replaces `dst` with `src`, retrying while the old file is still held.
    ///
    /// Belt and braces on top of `stop_process`: whatever it is that holds the
    /// image open - antivirus reading it, the loader unmapping it - is transient,
    /// and a second of patience beats an upgrade that silently does not happen.
    fn copy_over(src: &Path, dst: &Path) -> Result<(), String> {
        let mut last = String::new();
        for attempt in 0..COPY_TRIES {
            match fs::copy(src, dst) {
                Ok(_) => return Ok(()),
                Err(e) => {
                    last = e.to_string();
                    if attempt + 1 < COPY_TRIES {
                        thread::sleep(STOP_SETTLE);
                    }
                }
            }
        }
        Err(format!("не скопировать exe: {}", last))
    }

    const COPY_TRIES: usize = 6;

    fn same_file_bytes(a: &Path, b: &Path) -> bool {
        match (fs::read(a), fs::read(b)) {
            (Ok(x), Ok(y)) => x == y,
            _ => false,
        }
    }

    /// True when the installed copy is byte for byte this build. Without it an
    /// upgrade would leave the *previous* exe running the watchdog.
    fn installed_copy_is_current() -> bool {
        match env::current_exe() {
            Ok(src) => same_file_bytes(&src, &installed_exe()),
            Err(_) => false,
        }
    }

    /// Puts this build in `%ProgramData%` for the watchdog task. Cheap when the
    /// copy there is already this build.
    pub fn ensure_installed() -> Result<(), String> {
        if installed_copy_is_current() {
            return Ok(());
        }
        let src = env::current_exe().map_err(|e| format!("не найден путь к exe: {}", e))?;
        let dir = install_dir();
        fs::create_dir_all(&dir).map_err(|e| format!("не создать {}: {}", dir.display(), e))?;
        // An older watchdog may be running the copy about to be replaced.
        disable_watchdog();
        stop_process();
        copy_over(&src, &installed_exe())
    }

    /// Registers and starts the watchdog's logon task.
    ///
    /// Assumes the exe is already in `%ProgramData%` (`ensure_installed`).
    pub fn enable_watchdog() -> Result<(), String> {
        let exe = installed_exe();
        if !exe.exists() {
            return Err("exe не установлен в %ProgramData%".to_string());
        }
        let _ = crate::launch_guard::uninstall();
        // S4U is what keeps the logon silent. A task action run under the default
        // Interactive principal is handed a *visible* console (measured), so the
        // exe flashes a window on every logon during the moment before it can
        // call FreeConsole. S4U runs it outside any interactive session - same
        // user, no password stored, and the console it gets is hidden. It needs
        // the "log on as a batch job" right, so a machine that refuses falls back
        // to the old principal rather than ending up with no task at all.
        let cmd = format!(
            "Stop-ScheduledTask -TaskName '{task}' -ErrorAction SilentlyContinue; \
             $a=New-ScheduledTaskAction -Execute '{exe}' -Argument '{flag}'; \
             $t=New-ScheduledTaskTrigger -AtLogOn; \
             $s=New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries \
                  -DontStopIfGoingOnBatteries -MultipleInstances IgnoreNew \
                  -ExecutionTimeLimit ([TimeSpan]::Zero) \
                  -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1); \
             $d='Antigravity Unlocker: сторож патча'; \
             try {{ \
               $p=New-ScheduledTaskPrincipal -UserId \"$env:USERDOMAIN\\$env:USERNAME\" \
                    -LogonType S4U -RunLevel Limited; \
               Register-ScheduledTask -TaskName '{task}' -Action $a -Trigger $t -Settings $s \
                    -Principal $p -Description $d -Force -ErrorAction Stop | Out-Null }} \
             catch {{ \
               Register-ScheduledTask -TaskName '{task}' -Action $a -Trigger $t -Settings $s \
                    -Description $d -Force -ErrorAction Stop | Out-Null }}; \
             Start-ScheduledTask -TaskName '{task}' -ErrorAction SilentlyContinue",
            exe = exe.display(),
            flag = WATCHDOG_FLAG,
            task = WATCHDOG_TASK_NAME
        );
        let out = powershell(&cmd).ok_or_else(|| "не удалось запустить PowerShell".to_string())?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }

    pub fn disable_watchdog() {
        if let Err(e) = crate::launch_guard::uninstall() {
            crate::watchdog::log(&format!("Could not remove Desktop launch guard: {e}"));
        }
        let cmd = format!(
            "Stop-ScheduledTask -TaskName '{task}' -ErrorAction SilentlyContinue; \
             Unregister-ScheduledTask -TaskName '{task}' -Confirm:$false -ErrorAction SilentlyContinue",
            task = WATCHDOG_TASK_NAME
        );
        powershell(&cmd);
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// A name nothing could have registered must read as absent — i.e. a
        /// non-zero exit from `schtasks` is "no such task", not "the query
        /// failed". Deterministic on any machine.
        #[test]
        fn a_task_that_cannot_exist_reads_as_absent() {
            assert!(!task_exists("AG Unlocker no-such-task 4f2b9c"));
        }

        /// The exe must not sit under the user profile: a scheduled task cannot
        /// launch anything from there on a machine with anti-persistence
        /// heuristics.
        #[test]
        fn the_copy_is_installed_outside_the_user_profile() {
            let exe = installed_exe();
            assert_eq!(exe.parent(), Some(install_dir().as_path()));

            let program_data = env::var("ProgramData").unwrap_or_default();
            assert!(!program_data.is_empty());
            assert!(exe.starts_with(&program_data), "got {}", exe.display());

            if let Ok(local) = env::var("LOCALAPPDATA") {
                assert!(
                    !exe.starts_with(&local),
                    "the task would refuse to start it"
                );
            }
        }

        /// The upgrade path depends on spotting a stale installed copy.
        #[test]
        fn a_differing_installed_copy_is_detected() {
            let dir = env::temp_dir().join(format!("ag_watchdog_copy_test_{}", std::process::id()));
            fs::create_dir_all(&dir).expect("temp dir");
            let (a, b) = (dir.join("a.bin"), dir.join("b.bin"));

            fs::write(&a, b"build-one").unwrap();
            fs::write(&b, b"build-one").unwrap();
            assert!(
                same_file_bytes(&a, &b),
                "identical files must compare equal"
            );

            fs::write(&b, b"build-two").unwrap();
            assert!(!same_file_bytes(&a, &b), "a new build must be spotted");

            // A missing installation counts as "not current", so it gets installed.
            assert!(!same_file_bytes(&a, &dir.join("nothing-here.bin")));

            fs::remove_dir_all(&dir).ok();
        }
    }
}

// Unix watchdog installation and removal of legacy proxy services.
#[cfg(not(target_os = "windows"))]
mod unix_impl {
    use std::fs;
    use std::path::PathBuf;
    #[cfg(not(target_os = "macos"))]
    use std::process::Command;

    use super::WATCHDOG_FLAG;

    #[cfg(not(target_os = "macos"))]
    const UNIT_NAME: &str = "ag-unlocker-proxy.service";
    #[cfg(not(target_os = "macos"))]
    const WATCHDOG_UNIT_NAME: &str = "ag-unlocker-watchdog.service";

    fn home() -> String {
        std::env::var("HOME").unwrap_or_default()
    }

    fn xdg(var: &str, default_suffix: &str) -> PathBuf {
        let base = std::env::var(var)
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{}/{}", home(), default_suffix));
        PathBuf::from(base)
    }

    /// The service's own copy of the exe, under the XDG data dir - a user unit
    /// needs no root, so unlike Windows there is no `%ProgramData%`
    /// anti-persistence dance.
    pub fn install_dir() -> PathBuf {
        xdg("XDG_DATA_HOME", ".local/share").join("agunlocker")
    }

    /// The exe the background service runs.
    ///
    /// macOS: a copy of the whole `.app` when this process runs from one, so
    /// the service is the same signed app - the same bundle id and code hash -
    /// as the one the user grants App Management to, rather than a bare binary
    /// that needs a grant of its own; a bare `ag_watchdog` otherwise. Both
    /// replace `ag_proxy`, the name left from the removed proxy
    /// (`remove_other_service_copies`).
    pub fn installed_exe() -> PathBuf {
        #[cfg(target_os = "macos")]
        {
            service_exe_for(own_bundle().is_some())
        }
        #[cfg(not(target_os = "macos"))]
        {
            install_dir().join("ag_proxy")
        }
    }

    #[cfg(target_os = "macos")]
    const SERVICE_APP: &str = "Antigravity Unlocker.app";
    #[cfg(target_os = "macos")]
    const SERVICE_BIN: &str = "ag_watchdog";
    #[cfg(target_os = "macos")]
    const LEGACY_SERVICE_BIN: &str = "ag_proxy";

    /// The `.app` this process runs inside, if any.
    #[cfg(target_os = "macos")]
    fn own_bundle() -> Option<PathBuf> {
        std::env::current_exe()
            .ok()
            .and_then(|exe| crate::macos::bundle_of(&exe))
    }

    #[cfg(target_os = "macos")]
    fn service_exe_for(bundled: bool) -> PathBuf {
        if bundled {
            let name = std::env::current_exe()
                .ok()
                .and_then(|e| e.file_name().map(|n| n.to_os_string()))
                .unwrap_or_else(|| "ag_unlocker".into());
            install_dir()
                .join(SERVICE_APP)
                .join("Contents")
                .join("MacOS")
                .join(name)
        } else {
            install_dir().join(SERVICE_BIN)
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn unit_path() -> PathBuf {
        xdg("XDG_CONFIG_HOME", ".config")
            .join("systemd/user")
            .join(UNIT_NAME)
    }

    #[cfg(not(target_os = "macos"))]
    fn watchdog_unit_path() -> PathBuf {
        xdg("XDG_CONFIG_HOME", ".config")
            .join("systemd/user")
            .join(WATCHDOG_UNIT_NAME)
    }

    /// Runs `systemctl --user ...`; true on success. Best-effort: a machine
    /// without a user systemd manager (rare on a desktop) just fails the enable.
    #[cfg(not(target_os = "macos"))]
    fn systemctl(args: &[&str]) -> bool {
        Command::new("systemctl")
            .arg("--user")
            .args(args)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// The unit file existing is what "enabled" means here.
    #[cfg(not(target_os = "macos"))]
    pub fn is_enabled() -> bool {
        unit_path().exists()
    }

    /// The auto-patch watcher is a user unit of its own, beside the proxy's: the
    /// switch must be able to stand without the 400 bypass (it is the whole
    /// reason `ensure_installed` exists), and an update that replaces
    /// `language_server` under a running Antigravity is as real here as on
    /// Windows. The unit file existing is what "enabled" means, as for the proxy.
    #[cfg(not(target_os = "macos"))]
    pub fn is_watchdog_enabled() -> bool {
        watchdog_unit_path().exists()
    }

    #[cfg(not(target_os = "macos"))]
    pub fn is_running() -> bool {
        Command::new("systemctl")
            .args(["--user", "is-active", "--quiet", UNIT_NAME])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// A user unit running the installed copy with `flag`.
    #[cfg(not(target_os = "macos"))]
    fn unit_text(description: &str, flag: &str) -> String {
        let data_home = crate::utils::data_dir()
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_default()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%");
        format!(
            "[Unit]\n\
             Description={description}\n\
             After=default.target\n\n\
             [Service]\n\
             Environment=\"XDG_DATA_HOME={data_home}\"\n\
             ExecStart={exe} {flag}\n\
             Restart=on-failure\n\
             RestartSec=5\n\n\
             [Install]\n\
             WantedBy=default.target\n",
            exe = installed_exe().display(),
        )
    }

    /// Puts this exe where the units run it from. True when the copy on disk
    /// changed (a unit already running it then has to be restarted).
    fn install_copy() -> Result<bool, String> {
        #[cfg(target_os = "macos")]
        if let Some(app) = own_bundle() {
            return install_bundle_copy(&app);
        }
        let src = std::env::current_exe().map_err(|e| format!("нет пути к exe: {}", e))?;
        let dir = install_dir();
        let exe = installed_exe();
        fs::create_dir_all(&dir).map_err(|e| format!("не создать {}: {}", dir.display(), e))?;
        // Copy self so the unit survives the download folder being moved/removed.
        //
        // Never *over* the installed copy: Linux will not open a file a process
        // is executing for writing - ETXTBSY, «Text file busy (os error 26)» -
        // and that is exactly the state every upgrade finds, the previous
        // version's unit being up. A new file beside it renamed over the name is
        // allowed: the running process keeps the old inode, the name now points at
        // the new one, and the restart below starts it. Skipped when the bytes are
        // already the same, so switching the bypass on again does not cut the
        // tunnels a running proxy is carrying.
        let replaced = src != exe && !same_contents(&src, &exe);
        if replaced {
            use std::os::unix::fs::PermissionsExt;
            let fresh = dir.join(".service.new");
            fs::copy(&src, &fresh).map_err(|e| format!("копия exe: {}", e))?;
            let _ = fs::set_permissions(&fresh, fs::Permissions::from_mode(0o755));
            // A copy of a browser download keeps its quarantine flag, and
            // launchd would then be refused the binary by Gatekeeper.
            #[cfg(target_os = "macos")]
            crate::macos::strip_quarantine(&fresh);
            fs::rename(&fresh, &exe).map_err(|e| {
                let _ = fs::remove_file(&fresh);
                format!("замена exe: {}", e)
            })?;
        }
        Ok(replaced)
    }

    /// macOS: copies the whole `.app` the window runs from to `SERVICE_APP`, with
    /// `ditto` so the signature and the bundle layout come across intact. A
    /// directory cannot be renamed over a non-empty one, so the old copy is moved
    /// aside first; a service still running from it keeps its open image.
    #[cfg(target_os = "macos")]
    fn install_bundle_copy(app: &std::path::Path) -> Result<bool, String> {
        let exe_name = std::env::current_exe()
            .ok()
            .and_then(|e| e.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "ag_unlocker".into());
        install_bundle_copy_into(app, &install_dir(), &exe_name)
    }

    #[cfg(target_os = "macos")]
    fn install_bundle_copy_into(
        app: &std::path::Path,
        dir: &std::path::Path,
        exe_name: &str,
    ) -> Result<bool, String> {
        let dst = dir.join(SERVICE_APP);
        if app == dst {
            // The service's own copy asking to reinstall itself.
            return Ok(false);
        }
        fs::create_dir_all(dir).map_err(|e| format!("не создать {}: {}", dir.display(), e))?;
        let same = |rel: &[&str]| {
            let a = rel.iter().fold(app.to_path_buf(), |p, s| p.join(s));
            let b = rel.iter().fold(dst.clone(), |p, s| p.join(s));
            same_contents(&a, &b)
        };
        if same(&["Contents", "MacOS", exe_name]) && same(&["Contents", "Info.plist"]) {
            return Ok(false);
        }
        let fresh = dir.join(".service.app.new");
        let old = dir.join(".service.app.old");
        let _ = fs::remove_dir_all(&fresh);
        let _ = fs::remove_dir_all(&old);
        let copied = std::process::Command::new("/usr/bin/ditto")
            .arg(app)
            .arg(&fresh)
            .status()
            .map_err(|e| format!("ditto не запустился: {}", e))?;
        if !copied.success() {
            let _ = fs::remove_dir_all(&fresh);
            return Err(format!("копия приложения не удалась (ditto: {})", copied));
        }
        crate::macos::strip_quarantine(&fresh);
        if dst.exists() {
            fs::rename(&dst, &old).map_err(|e| format!("замена приложения: {}", e))?;
        }
        if let Err(e) = fs::rename(&fresh, &dst) {
            // Put the previous copy back rather than leave the service nothing.
            let _ = fs::rename(&old, &dst);
            let _ = fs::remove_dir_all(&fresh);
            return Err(format!("замена приложения: {}", e));
        }
        let _ = fs::remove_dir_all(&old);
        Ok(true)
    }

    /// macOS: removes the service copies the current one replaced - the bare
    /// binary or the bundle, whichever is not in use, and the old `ag_proxy`.
    /// Called once the agent points at the new copy, so nothing runs from these.
    #[cfg(target_os = "macos")]
    fn remove_other_service_copies() {
        let current = installed_exe();
        let dir = install_dir();
        for bin in [SERVICE_BIN, LEGACY_SERVICE_BIN] {
            let path = dir.join(bin);
            if path != current {
                let _ = fs::remove_file(path);
            }
        }
        if !current.starts_with(dir.join(SERVICE_APP)) {
            let _ = fs::remove_dir_all(dir.join(SERVICE_APP));
        }
    }

    /// Whether two files hold the same bytes. Unreadable counts as different, so
    /// the copy is attempted and says what went wrong.
    fn same_contents(a: &std::path::Path, b: &std::path::Path) -> bool {
        match (fs::metadata(a), fs::metadata(b)) {
            (Ok(ma), Ok(mb)) if ma.len() == mb.len() => {}
            _ => return false,
        }
        match (fs::read(a), fs::read(b)) {
            (Ok(x), Ok(y)) => x == y,
            _ => false,
        }
    }

    /// Writes the watcher's user unit and starts it. Only the file and the unit:
    /// the proxy unit is not touched, so auto-patch on its own never switches the
    /// 400 bypass on.
    #[cfg(not(target_os = "macos"))]
    pub fn enable_watchdog() -> Result<(), String> {
        let replaced = install_copy()?;
        let up = watchdog_unit_path();
        if let Some(p) = up.parent() {
            fs::create_dir_all(p).map_err(|e| format!("не создать {}: {}", p.display(), e))?;
        }
        let unit = unit_text("Antigravity Unlocker auto-patch", WATCHDOG_FLAG);
        let unit_changed = fs::read_to_string(&up).map_or(true, |old| old != unit);
        fs::write(&up, unit).map_err(|e| format!("не записать юнит: {}", e))?;
        systemctl(&["daemon-reload"]);
        if !systemctl(&["enable", "--now", WATCHDOG_UNIT_NAME]) {
            return Err("не удалось запустить systemd-юнит (systemctl --user)".to_string());
        }
        if (replaced || unit_changed) && !systemctl(&["restart", WATCHDOG_UNIT_NAME]) {
            return Err(
                "автопатч записан, но служба не перезапустилась (systemctl --user)".to_string(),
            );
        }
        Ok(())
    }

    /// The copy the units run from has to be there before either of them starts.
    /// Starting the proxy here would switch the 400 bypass on behind the user's
    /// back, so this is only the file.
    pub fn ensure_installed() -> Result<(), String> {
        install_copy().map(|_| ())
    }

    #[cfg(not(target_os = "macos"))]
    pub fn disable_watchdog() {
        systemctl(&["disable", "--now", WATCHDOG_UNIT_NAME]);
        let _ = fs::remove_file(watchdog_unit_path());
        systemctl(&["daemon-reload"]);
    }

    /// Stops and removes the user unit and the installed copy. Quiet success even
    /// when nothing was installed, so the undo menus never error.
    #[cfg(not(target_os = "macos"))]
    pub fn disable() -> Result<(), String> {
        systemctl(&["disable", "--now", UNIT_NAME]);
        let _ = fs::remove_file(unit_path());
        systemctl(&["daemon-reload"]);
        // Both services share the executable. Keep it for a registered watcher
        // or a watcher still running after its unit file was removed.
        if !is_watchdog_enabled()
            && !systemctl(&["is-active", "--quiet", WATCHDOG_UNIT_NAME])
        {
            let _ = fs::remove_file(installed_exe());
            let _ = fs::remove_dir(install_dir());
        }
        Ok(())
    }

    // ---- macOS: launchd user agents in place of the systemd user units (S80).
    // Same copy (`install_copy`), same flags, same data dir handed to the job;
    // `~/Library/LaunchAgents/<label>.plist` existing is what "enabled" means.

    #[cfg(target_os = "macos")]
    const PROXY_LABEL: &str = "com.agunlocker.proxy";
    #[cfg(target_os = "macos")]
    const WATCHDOG_LABEL: &str = "com.agunlocker.watchdog";

    /// The agent's plist: the installed copy with `flag`, kept alive, with the
    /// data dir the window reads (`utils::data_dir()` follows `XDG_DATA_HOME`, which
    /// launchd does not carry).
    #[cfg(target_os = "macos")]
    fn agent_text(label: &str, flag: &str) -> String {
        let data_home = crate::utils::data_dir()
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        crate::macos::agent_plist(
            label,
            &[installed_exe().display().to_string(), flag.to_string()],
            &[("XDG_DATA_HOME", data_home)],
            true,
            Some(crate::macos::APP_BUNDLE_ID),
        )
    }

    #[cfg(target_os = "macos")]
    pub fn is_enabled() -> bool {
        crate::macos::agent_exists(PROXY_LABEL)
    }

    #[cfg(target_os = "macos")]
    pub fn is_watchdog_enabled() -> bool {
        crate::macos::agent_exists(WATCHDOG_LABEL)
    }

    #[cfg(target_os = "macos")]
    pub fn is_running() -> bool {
        crate::macos::agent_is_running(PROXY_LABEL)
    }

    #[cfg(target_os = "macos")]
    pub fn is_watchdog_running() -> bool {
        crate::macos::agent_is_running(WATCHDOG_LABEL)
    }

    #[cfg(target_os = "macos")]
    pub fn enable_watchdog() -> Result<(), String> {
        let replaced = install_copy()?;
        let changed = crate::macos::agent_install(
            WATCHDOG_LABEL,
            &agent_text(WATCHDOG_LABEL, WATCHDOG_FLAG),
        )?;
        if replaced && !changed && !crate::macos::agent_restart(WATCHDOG_LABEL) {
            return Err("автопатч записан, но служба не перезапустилась (launchctl)".to_string());
        }
        remove_other_service_copies();
        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub fn disable_watchdog() {
        crate::macos::agent_remove(WATCHDOG_LABEL);
    }

    #[cfg(target_os = "macos")]
    pub fn disable() -> Result<(), String> {
        crate::macos::agent_remove(PROXY_LABEL);
        // Removing the proxy agent must not remove the live watchdog's image.
        if !is_watchdog_enabled() && !crate::macos::agent_is_running(WATCHDOG_LABEL) {
            let dir = install_dir();
            let _ = fs::remove_dir_all(dir.join(SERVICE_APP));
            let _ = fs::remove_file(dir.join(SERVICE_BIN));
            let _ = fs::remove_file(dir.join(LEGACY_SERVICE_BIN));
            let _ = fs::remove_dir(&dir);
        }
        Ok(())
    }

    #[cfg(all(test, target_os = "macos"))]
    mod tests {
        use super::*;

        #[test]
        fn the_service_runs_the_app_copy_or_a_bare_watchdog() {
            let app = service_exe_for(true);
            assert!(app.starts_with(install_dir().join(SERVICE_APP).join("Contents/MacOS")));
            assert_eq!(service_exe_for(false), install_dir().join(SERVICE_BIN));
        }

        /// The copy is the whole bundle, made once, replaced only when the app
        /// changed, and a replacement leaves no `.new`/`.old` beside it.
        #[test]
        fn the_app_is_copied_whole_and_only_when_it_changed() {
            let base = std::env::temp_dir().join(format!("ag_service_copy_{}", std::process::id()));
            let _ = fs::remove_dir_all(&base);
            let app = base.join("src").join("Antigravity Unlocker.app");
            fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
            fs::write(app.join("Contents/MacOS/ag_unlocker"), b"v1").unwrap();
            fs::write(app.join("Contents/Info.plist"), b"<plist/>").unwrap();
            let dir = base.join("data");

            assert_eq!(install_bundle_copy_into(&app, &dir, "ag_unlocker"), Ok(true));
            let copy = dir.join(SERVICE_APP);
            assert_eq!(fs::read(copy.join("Contents/MacOS/ag_unlocker")).unwrap(), b"v1");
            assert_eq!(install_bundle_copy_into(&app, &dir, "ag_unlocker"), Ok(false));

            fs::write(app.join("Contents/MacOS/ag_unlocker"), b"v2").unwrap();
            assert_eq!(install_bundle_copy_into(&app, &dir, "ag_unlocker"), Ok(true));
            assert_eq!(fs::read(copy.join("Contents/MacOS/ag_unlocker")).unwrap(), b"v2");
            let leftovers: Vec<_> = fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(leftovers, vec![SERVICE_APP.to_string()]);
            // The service's own copy asking again is a no-op.
            assert_eq!(install_bundle_copy_into(&copy, &dir, "ag_unlocker"), Ok(false));
            fs::remove_dir_all(&base).ok();
        }
    }
}
