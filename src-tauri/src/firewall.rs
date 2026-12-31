//! The one thing a phone needs that the app cannot grant itself: an inbound
//! Windows Firewall rule for the bundled node, which is the process that listens
//! on the LAN.
//!
//! Windows only ever lets an administrator change the firewall, so the honest
//! flow is: the app asks once through UAC, and the switch in the UI is honest
//! about whether the rule is there. Off Windows everything reports "allowed",
//! because there is no equivalent gate to open.

use std::path::Path;
use std::process::{Command, Stdio};

#[cfg(windows)]
const RULE: &str = "Immich Desktop server (private networks)";

/// Earlier versions opened the server on public networks too, under this name.
#[cfg(windows)]
const OLD_RULE: &str = "Immich Desktop server";

/// Whether the rule exists **and** points at this build's node.
///
/// The program path matters after a reinstall into another folder: the name would
/// still match while the rule pointed at an executable that is no longer there.
/// `netsh` exits non-zero when nothing matches — language independent — and the
/// path appears verbatim in its output whatever the display language.
pub fn allowed(_program: &Path) -> bool {
    #[cfg(not(windows))]
    {
        return true;
    }

    #[cfg(windows)]
    {
        // The old public rule still standing counts as not done.
        match show(RULE) {
            Some(text) => text.contains(&native(_program).to_lowercase()) && show(OLD_RULE).is_none(),
            None => false,
        }
    }
}

/// The path as `netsh` and the registry spell it: backslashes, no verbatim
/// prefix. Forward slashes are refused outright — "the application contains
/// invalid characters" — even though Windows accepts them everywhere else.
fn native(path: &Path) -> String {
    crate::layout::plain(path).replace('/', "\\")
}

/// `netsh` output for a rule, or `None` when no rule matches.
#[cfg(windows)]
fn show(rule: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;
    let output = Command::new("netsh")
        .creation_flags(0x0800_0000) // no console window
        .args([
            "advfirewall",
            "firewall",
            "show",
            "rule",
            &format!("name={rule}"),
            "verbose",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).to_lowercase())
}

/// Create the rule, asking for elevation. Returns whether it ended up in place.
///
/// The elevation is `ShellExecuteW` with the `runas` verb: one UAC prompt and no
/// interpreter in between. A PowerShell one-liner doing the same thing is what
/// Windows Defender deletes as `Trojan:PowerShell/Powdow`, and it deleted this
/// application the first time it tried.
pub fn install(program: &Path) -> bool {
    #[cfg(not(windows))]
    {
        let _ = program;
        return true;
    }

    #[cfg(windows)]
    {
        if allowed(program) {
            return true;
        }

        let target = native(program);
        // One netsh command per call, so replacing a rule asks more than once.
        // Each is waited for: a delete still running could remove the new rule.
        for old in [OLD_RULE, RULE] {
            if show(old).is_some()
                && !elevate(&format!("advfirewall firewall delete rule name=\"{old}\""))
            {
                return false;
            }
        }
        elevate(&format!(
            "advfirewall firewall add rule name=\"{RULE}\" dir=in action=allow program=\"{target}\" enable=yes profile=private,domain"
        ));

        // The elevated process reports nothing back; the rule is the answer.
        allowed(program)
    }
}

/// Run netsh as administrator and wait for it. False if the prompt was declined.
#[cfg(windows)]
fn elevate(arguments: &str) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{WaitForSingleObject, INFINITE};
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let verb: Vec<u16> = "runas\0".encode_utf16().collect();
    let file: Vec<u16> = "netsh\0".encode_utf16().collect();
    let params: Vec<u16> = arguments.encode_utf16().chain(std::iter::once(0)).collect();

    // SAFETY: the strings outlive the call, and the handle is closed once.
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ptr();
        info.nShow = SW_HIDE;
        if ShellExecuteExW(&mut info) == 0 || info.hProcess.is_null() {
            return false;
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        CloseHandle(info.hProcess);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn netsh_gets_backslashes() {
        // netsh refuses "C:/.../node.exe" with "invalid characters", and the
        // rule's own output comes back with backslashes, so both sides must agree.
        assert_eq!(
            native(Path::new("C:/Users/me/Immich Desktop/runtime/node/node.exe")),
            "C:\\Users\\me\\Immich Desktop\\runtime\\node\\node.exe"
        );
    }
}
