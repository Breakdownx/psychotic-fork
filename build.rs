extern crate winres;

use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::path::Path;

/// Reads a `const NAME: &str = "..."` literal straight out of src/canary.rs, so
/// the source stays the single source of truth for the build script, the binary
/// and tools/canary_check.py alike.
fn const_from_canary_rs(src: &str, name: &str) -> String {
    let needle = format!("pub const {}: &str = \"", name);
    let start = src
        .find(&needle)
        .unwrap_or_else(|| panic!("{} not found in src/canary.rs", name))
        + needle.len();
    let rest = &src[start..];
    let end = rest
        .find('"')
        .unwrap_or_else(|| panic!("unterminated {} literal in src/canary.rs", name));
    rest[..end].to_string()
}

/// Must stay identical to canary::token_for() and to tools/canary_check.py.
fn token_for(seed: &str, sep: &str, version: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(seed.as_bytes());
    hasher.update(sep.as_bytes());
    hasher.update(version.as_bytes());
    let hex = hex::encode(hasher.finalize()).to_uppercase();
    format!("AGU-{}-{}-{}", &hex[0..5], &hex[5..10], &hex[10..15])
}

fn main() {
    println!("cargo:rerun-if-changed=src/canary.rs");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=AG_RELEASES_REPO");

    // The fork's version is Cargo.toml's and nothing else (since 1.0.0, its own
    // numbering): the window, --version, --status and the update check all read
    // CARGO_PKG_VERSION, and the release tag has to be v<this>. The
    // AG_FULL_VERSION override of the 2.35.x scheme (2.35.1_1, ...) is gone.
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let canary_src = fs::read_to_string("src/canary.rs").expect("src/canary.rs is missing");
    let seed = const_from_canary_rs(&canary_src, "CANARY_SEED");
    let sep = const_from_canary_rs(&canary_src, "CANARY_SEP");
    let static_canary = const_from_canary_rs(&canary_src, "STATIC_CANARY");
    let release_token = token_for(&seed, &sep, &version);

    // Emitted for canary.rs to include!(), so the token itself is a literal in
    // .rdata rather than something computed at runtime - a plain `strings` dump
    // of an unpacked binary shows it.
    let out = Path::new(&env::var("OUT_DIR").expect("OUT_DIR unset")).join("canary_gen.rs");
    fs::write(
        &out,
        format!(
            "/// Canary for this exact release, derived from CANARY_SEED + version.\n\
             pub const RELEASE_TOKEN: &str = \"{}\";\n",
            release_token
        ),
    )
    .expect("failed to write canary_gen.rs");

    // Visible to anyone running the build, and to build_rust.py's release log.
    println!(
        "cargo:warning=release canary {} (v{})",
        release_token, version
    );

    if env::var("CARGO_CFG_TARGET_OS").unwrap() == "windows" {
        let mut res = winres::WindowsResource::new();
        res.set_icon("icon.ico");
        // The name the window and the release use, shown in the exe's
        // Properties and in Task Manager.
        res.set("FileDescription", "Antigravity Unlocker");
        res.set("ProductName", "Antigravity Unlocker");
        res.set("LegalCopyright", "Brent t.me/nova_txt");
        // Copyright management information in the version resource: survives
        // UPX (the resource directory stays readable on the packed file) and is
        // visible in the file's Properties dialog without any tooling.
        res.set(
            "LegalTrademarks",
            "Antigravity Unlocker (c) 2026 Brent - github.com/confeden/Antigravity",
        );
        res.set(
            "Comments",
            &format!(
                "Antigravity Unlocker (c) 2026 Brent, t.me/nova_txt. \
                 Origin: github.com/confeden/Antigravity. \
                 Non-Commercial & Restricted Use License - derivative works not permitted. \
                 mark {} build {}",
                static_canary, release_token
            ),
        );
        // Cargo.toml's version, the one the binary reports.
        res.set("FileVersion", &version);
        res.set("ProductVersion", &version);
        if let Some(toolkit) = cross_rc_toolkit() {
            res.set_toolkit_path(&toolkit);
        }
        res.compile().unwrap();
    }
}

/// Building the Windows exe on macOS or Linux (`cargo xwin build --target
/// x86_64-pc-windows-msvc`): there is no `rc.exe`, but LLVM's `llvm-rc` takes
/// the same arguments, and winres looks for `<toolkit>/rc.exe` before anything
/// else. So a folder holding an `rc.exe` wrapper around it is handed over as
/// the toolkit. `LLVM_RC` names the tool, otherwise it is looked up on `PATH`
/// (Homebrew: `/opt/homebrew/opt/llvm/bin`). `None` on a Windows host and for
/// the GNU target, which winres handles itself.
fn cross_rc_toolkit() -> Option<String> {
    let host_is_windows = env::var("HOST").is_ok_and(|h| h.contains("windows"));
    if host_is_windows || env::var("CARGO_CFG_TARGET_ENV").ok().as_deref() != Some("msvc") {
        return None;
    }
    println!("cargo:rerun-if-env-changed=LLVM_RC");
    let llvm_rc = env::var_os("LLVM_RC")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            env::split_paths(&env::var_os("PATH")?)
                .map(|dir| dir.join("llvm-rc"))
                .find(|p| p.is_file())
        })
        .expect("llvm-rc not found: put LLVM's bin on PATH or set LLVM_RC (brew install llvm)");
    let dir = Path::new(&env::var("OUT_DIR").expect("OUT_DIR unset")).join("rc-toolkit");
    fs::create_dir_all(&dir).expect("failed to create rc-toolkit");
    let wrapper = dir.join("rc.exe");
    // winres passes rc.exe's own syntax: `/I<dir> /fo<out> <abs input>`. On a
    // Unix host llvm-rc reads a leading `/` as the start of a path, so the
    // switches are rewritten to `-I`/`-fo`, and the input is passed by name
    // from its own folder (an absolute `/Users/...` would parse as `/U`).
    let script = format!(
        "#!/bin/sh\n\
         for a do\n\
           shift\n\
           case \"$a\" in\n\
             /I*) set -- \"$@\" -I \"${{a#/I}}\" ;;\n\
             /fo*) set -- \"$@\" -fo \"${{a#/fo}}\" ;;\n\
             *) cd \"$(dirname \"$a\")\" && set -- \"$@\" \"$(basename \"$a\")\" ;;\n\
           esac\n\
         done\n\
         exec '{}' \"$@\"\n",
        llvm_rc.display()
    );
    // An earlier build may have left a link here; writing through it would
    // land in llvm-rc itself.
    let _ = fs::remove_file(&wrapper);
    fs::write(&wrapper, script).expect("failed to write the rc.exe wrapper");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))
            .expect("failed to make the rc.exe wrapper executable");
    }
    Some(dir.to_string_lossy().into_owned())
}
