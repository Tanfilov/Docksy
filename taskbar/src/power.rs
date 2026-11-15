//! Power and session actions for the Start panel, the Start button's menu and the
//! battery panel: turn off screen, lock, sign out, sleep, hibernate, shut down,
//! restart, and the "Update and ..." variants when Windows has updates waiting.
//!
//! `power_menu()` offers the same choices Windows' own power menu would, read fresh
//! each time: what the PC supports, Control Panel's "Show in power menu" boxes,
//! policies that hide them, and pending updates.

use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LUID, WPARAM},
    Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
        TOKEN_PRIVILEGES, TOKEN_QUERY,
    },
    System::{
        Power::{GetPwrCapabilities, SYSTEM_POWER_CAPABILITIES, SetSuspendState},
        Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_ANY, RRF_RT_REG_DWORD, RegGetValueW},
        Shutdown::{
            EWX_LOGOFF, ExitWindowsEx, InitiateShutdownW, LockWorkStation, SHUTDOWN_FLAGS, SHUTDOWN_INSTALL_UPDATES,
            SHUTDOWN_POWEROFF, SHUTDOWN_REASON, SHUTDOWN_RESTART,
        },
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
    UI::WindowsAndMessaging::{SC_MONITORPOWER, SendMessageW, WM_SYSCOMMAND},
};
use windows::core::{HSTRING, PCWSTR, w};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Power {
    ScreenOff,
    Lock,
    SignOut,
    Sleep,
    Hibernate,
    UpdateShutdown,
    Shutdown,
    UpdateRestart,
    Restart,
}

impl Power {
    pub fn label(self) -> &'static str {
        match self {
            Power::ScreenOff => "Turn off screen",
            Power::Lock => "Lock",
            Power::SignOut => "Sign out",
            Power::Sleep => "Sleep",
            Power::Hibernate => "Hibernate",
            Power::UpdateShutdown => "Update and shut down",
            Power::Shutdown => "Shut down",
            Power::UpdateRestart => "Update and restart",
            Power::Restart => "Restart",
        }
    }

    /// `hwnd`: one of our windows (its default window procedure turns the screen off).
    pub fn run(self, hwnd: HWND) {
        crate::log!("power: {:?}", self);
        unsafe {
            match self {
                Power::ScreenOff => crate::screenoff::start(),
                Power::Lock => {
                    let _ = LockWorkStation();
                }
                Power::SignOut => {
                    let _ = ExitWindowsEx(EWX_LOGOFF, SHUTDOWN_REASON(0));
                }
                Power::Sleep => {
                    let mut caps = SYSTEM_POWER_CAPABILITIES::default();
                    if GetPwrCapabilities(&mut caps) && caps.AoAc {
                        // Modern Standby PCs (no S3 sleep): turning the screen off is
                        // how they go to sleep; SetSuspendState would hibernate instead
                        SendMessageW(hwnd, WM_SYSCOMMAND, Some(WPARAM(SC_MONITORPOWER as usize)), Some(LPARAM(2)));
                    } else {
                        let _ = SetSuspendState(false, false, false);
                    }
                }
                Power::Hibernate => {
                    let _ = SetSuspendState(true, false, false);
                }
                // shutdown.exe holds the needed privilege handling; /hybrid keeps fast
                // startup, like Start's "Shut down" (only when fast startup is on)
                Power::Shutdown => {
                    if fast_startup_on() {
                        run_hidden("shutdown.exe", &["/s", "/hybrid", "/t", "0"]);
                    } else {
                        run_hidden("shutdown.exe", &["/s", "/t", "0"]);
                    }
                }
                Power::Restart => run_hidden("shutdown.exe", &["/r", "/t", "0"]),
                // shutdown.exe can't install updates on the way down; InitiateShutdown can
                Power::UpdateShutdown => shutdown_installing_updates(SHUTDOWN_POWEROFF),
                Power::UpdateRestart => shutdown_installing_updates(SHUTDOWN_RESTART),
            }
        }
    }
}

/// The Start panel's power button, in Windows' order: Docksy's "Turn off screen",
/// then Sleep, Hibernate, (Update and) Shut down, (Update and) Restart.
pub fn power_menu() -> Vec<Power> {
    let mut items = vec![Power::ScreenOff];
    items.extend(windows_power_choices());
    items
}

/// What Windows' own power menu shows right now.
pub fn windows_power_choices() -> Vec<Power> {
    // "Remove and prevent access to the Shut Down, Restart, Sleep, and Hibernate commands"
    if policy_explorer("NoClose") == Some(1) {
        return Vec::new();
    }
    let mut caps = SYSTEM_POWER_CAPABILITIES::default();
    let caps_ok = unsafe { GetPwrCapabilities(&mut caps) };
    let mut items = Vec::new();
    let can_sleep = caps_ok && (caps.SystemS1 || caps.SystemS2 || caps.SystemS3 || caps.AoAc);
    // Control Panel > Power Options > "Show in Power menu": Sleep on, Hibernate off by
    // default; the policy of the same name wins over the box
    if can_sleep && show_option("ShowSleepOption", true) {
        items.push(Power::Sleep);
    }
    let can_hibernate = caps_ok && caps.SystemS4 && caps.HiberFilePresent;
    if can_hibernate && show_option("ShowHibernateOption", false) {
        items.push(Power::Hibernate);
    }
    let updates = updates_pending();
    if updates {
        items.push(Power::UpdateShutdown);
    }
    items.push(Power::Shutdown);
    if updates {
        items.push(Power::UpdateRestart);
    }
    items.push(Power::Restart);
    items
}

/// A "Show in Power menu" choice: policy first, then Control Panel's box, then the default.
fn show_option(name: &str, default: bool) -> bool {
    if let Some(v) = reg_dword(HKEY_LOCAL_MACHINE, r"SOFTWARE\Policies\Microsoft\Windows\Explorer", name) {
        return v != 0;
    }
    match reg_dword(HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\FlyoutMenuSettings", name) {
        Some(v) => v != 0,
        None => default,
    }
}

fn policy_explorer(name: &str) -> Option<u32> {
    let key = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\Explorer";
    reg_dword(HKEY_CURRENT_USER, key, name).or_else(|| reg_dword(HKEY_LOCAL_MACHINE, key, name))
}

/// Windows Update has something to install on the way down (what makes Windows show
/// "Update and shut down" / "Update and restart"), unless policy hides those choices.
fn updates_pending() -> bool {
    if reg_dword(HKEY_LOCAL_MACHINE, r"SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU", "NoAUShutdownOption") == Some(1) {
        return false;
    }
    let flyout = reg_dword(HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\WindowsUpdate\Orchestrator", "ShutdownFlyoutOptions");
    flyout.is_some_and(|v| v != 0)
        || reg_key_exists(HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired")
}

fn fast_startup_on() -> bool {
    reg_dword(HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Control\Session Manager\Power", "HiberbootEnabled") == Some(1)
}

fn reg_dword(root: HKEY, subkey: &str, name: &str) -> Option<u32> {
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let ok = unsafe {
        RegGetValueW(
            root,
            &HSTRING::from(subkey),
            &HSTRING::from(name),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        )
    }
    .is_ok();
    ok.then_some(value)
}

fn reg_key_exists(root: HKEY, subkey: &str) -> bool {
    // the key's default value may be absent: any answer other than "not found" means it's there
    let r = unsafe { RegGetValueW(root, &HSTRING::from(subkey), PCWSTR::null(), RRF_RT_ANY, None, None, None) };
    r.0 != 2 // ERROR_FILE_NOT_FOUND
}

/// Shut down or restart, installing waiting updates first.
fn shutdown_installing_updates(kind: SHUTDOWN_FLAGS) {
    unsafe {
        enable_shutdown_privilege();
        // SHTDN_REASON_MAJOR_OPERATINGSYSTEM | MINOR_UPGRADE | FLAG_PLANNED, as Windows Update uses
        let reason = SHUTDOWN_REASON(0x0002_0000 | 0x0000_0003 | 0x8000_0000);
        let err = InitiateShutdownW(PCWSTR::null(), PCWSTR::null(), 0, kind | SHUTDOWN_INSTALL_UPDATES, reason);
        if err != 0 {
            crate::log!("power: InitiateShutdown failed: {err}");
        }
    }
}

unsafe fn enable_shutdown_privilege() {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token).is_err() {
            return;
        }
        let mut luid = LUID::default();
        if LookupPrivilegeValueW(PCWSTR::null(), w!("SeShutdownPrivilege"), &mut luid).is_ok() {
            let tp = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
            };
            let _ = AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None);
        }
        let _ = CloseHandle(token);
    }
}

fn run_hidden(exe: &str, args: &[&str]) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if let Err(e) = std::process::Command::new(exe).args(args).creation_flags(CREATE_NO_WINDOW).spawn() {
        crate::log!("power: {exe} failed: {e}");
    }
}
