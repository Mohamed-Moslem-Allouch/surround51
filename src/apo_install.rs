//! Built-in 1-click installer & uninstaller for our own `surround51_apo.dll`.
//!
//! Zero external software required: registers our COM APO directly into Windows'
//! `AudioProcessingObjects` registry, safely chains it alongside Realtek's original
//! EFX APO on `PKEY_CompositeFX_EndpointEffectClsid`, sets up `live_state.bin` ACLs
//! for `LOCAL SERVICE` + `Users`, and restarts `Audiosrv` so 5.1 takes effect immediately.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use surround51_apo::apo_interface_iids;
use surround51_apo::shared::{
    APO_CLSID_STR, DspSnapshot, INSTALL_DIR, INSTALLED_DLL_PATH, MappedState, PROGRAM_DATA_DIR,
    SHARED_STATE_PATH,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LUID, LocalFree};
use windows::Win32::Security::Authorization::{
    EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW, SE_REGISTRY_KEY, SetEntriesInAclW,
    SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
};
use windows::Win32::Security::{
    ACL, AdjustTokenPrivileges, AllocateAndInitializeSid, DACL_SECURITY_INFORMATION, FreeSid,
    LookupPrivilegeValueW, NO_INHERITANCE, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SE_PRIVILEGE_ENABLED, SID_IDENTIFIER_AUTHORITY, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
    TOKEN_QUERY,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_DWORD, REG_MULTI_SZ, REG_OPTION_NON_VOLATILE,
    REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{GUID, PCWSTR, PWSTR};

/// `PKEY_CompositeFX_ModeEffectClsid` (`{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},14` — pure float32 MFX stage).
const COMPOSITE_MFX_VALUE: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},14";
/// `PKEY_CompositeFX_EndpointEffectClsid` (`{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},15` — cleaned up on upgrade/uninstall).
const COMPOSITE_EFX_VALUE: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},15";
const BACKUP_FILE: &str = r"C:\ProgramData\Surround51\backup.json";
const INSTALL_ERROR_FILE: &str = r"C:\ProgramData\Surround51\last_install_error.txt";
const WAKE_COOLDOWN_FILE: &str = r"C:\ProgramData\Surround51\last_wake_recover";
const OLD_DLL_PATH: &str = r"C:\Program Files\Surround51\surround51_apo.old.dll";
const INSTALLED_EXE_PATH: &str = r"C:\Program Files\Surround51\Surround51.exe";
const OLD_EXE_PATH: &str = r"C:\Program Files\Surround51\Surround51.old.exe";
const WAKE_TASK_NAME: &str = r"\Surround51\WakeRecovery";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn silent_cmd(program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// Returns `true` when the local `surround51_apo.dll` or `Surround51.exe` differs
/// from the installed copy in `C:\Program Files\Surround51\`.
pub fn is_dll_update_available() -> bool {
    if let Ok(src) = locate_source_dll()
        && src != Path::new(INSTALLED_DLL_PATH)
        && file_is_newer_or_different(&src, Path::new(INSTALLED_DLL_PATH))
    {
        return true;
    }
    if let Ok(cur_exe) = std::env::current_exe()
        && cur_exe != Path::new(INSTALLED_EXE_PATH)
        && (!Path::new(INSTALLED_EXE_PATH).exists()
            || file_is_newer_or_different(&cur_exe, Path::new(INSTALLED_EXE_PATH)))
    {
        return true;
    }
    false
}

fn file_is_newer_or_different(src: &Path, dst: &Path) -> bool {
    let (Ok(a), Ok(b)) = (std::fs::metadata(src), std::fs::metadata(dst)) else {
        return false;
    };
    if a.len() != b.len() {
        return true;
    }
    match (a.modified(), b.modified()) {
        (Ok(ta), Ok(tb)) => ta > tb,
        _ => false,
    }
}

pub fn take_last_install_error() -> Option<String> {
    let txt = std::fs::read_to_string(INSTALL_ERROR_FILE).ok()?;
    let _ = std::fs::remove_file(INSTALL_ERROR_FILE);
    let trimmed = txt.trim().to_owned();
    (!trimmed.is_empty()).then_some(trimmed)
}

pub fn record_install_error(err: &anyhow::Error) {
    let _ = std::fs::create_dir_all(PROGRAM_DATA_DIR);
    let _ = std::fs::write(INSTALL_ERROR_FILE, format!("{err:#}"));
}

#[derive(Serialize, Deserialize)]
struct FxBackup {
    endpoint_guid: String,
    original_efx_clsids: Vec<String>,
}

pub fn endpoint_guid(endpoint_id: &str) -> &str {
    endpoint_id.rsplit('.').next().unwrap_or(endpoint_id)
}

/// Checks whether our native `surround51_apo.dll` is installed AND attached to `endpoint_id`.
pub fn is_installed_on(endpoint_id: &str) -> bool {
    if !Path::new(INSTALLED_DLL_PATH).exists() {
        return false;
    }
    let clsid_key = format!(r"SOFTWARE\Classes\CLSID\{APO_CLSID_STR}\InprocServer32");
    if !reg_key_exists(HKEY_LOCAL_MACHINE, &clsid_key) {
        return false;
    }
    let guid = endpoint_guid(endpoint_id);
    if guid.is_empty() {
        return false;
    }
    let fx_key = format!(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render\{guid}\FxProperties"
    );
    read_multi_sz(HKEY_LOCAL_MACHINE, &fx_key, COMPOSITE_MFX_VALUE)
        .is_some_and(|list| list.iter().any(|s| s.eq_ignore_ascii_case(APO_CLSID_STR)))
}

/// Launches `Surround51.exe` elevated via standard Windows UAC to install or uninstall our APO.
pub fn launch_elevated(flag: &str, endpoint_id: &str) -> Result<()> {
    let exe = std::env::current_exe().context("Failed to locate Surround51.exe")?;
    let params = format!("{flag} \"{endpoint_id}\"");
    let verb = to_wide("runas");
    let file = to_wide(&exe.to_string_lossy());
    let args = to_wide(&params);
    let ret = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR(args.as_ptr()),
            PCWSTR::null(),
            SW_HIDE,
        )
    };
    if (ret.0 as usize) <= 32 {
        bail!("Administrator permission was cancelled or denied.");
    }
    Ok(())
}

/// Installs `surround51_apo.dll`, chains it into the 5.1 speaker's EFX list, and restarts `Audiosrv`.
pub fn install_on_endpoint(endpoint_id: &str, initial: &DspSnapshot) -> Result<()> {
    let guid = endpoint_guid(endpoint_id);
    if guid.is_empty() {
        bail!("Invalid audio endpoint ID");
    }

    let source_dll = locate_source_dll()?;
    std::fs::create_dir_all(INSTALL_DIR)
        .with_context(|| format!("Failed to create {INSTALL_DIR}"))?;
    std::fs::create_dir_all(PROGRAM_DATA_DIR)
        .with_context(|| format!("Failed to create {PROGRAM_DATA_DIR}"))?;

    // Clear any stale diagnostic/error files and initialize 128-byte shared-memory state file.
    let _ = std::fs::remove_file(r"C:\ProgramData\Surround51\apo_diag.txt");
    let _ = std::fs::remove_file(INSTALL_ERROR_FILE);
    let _mapped = MappedState::open_or_create_writable(SHARED_STATE_PATH, initial)
        .context("Failed to initialize shared state file")?;
    drop(_mapped);

    // Grant Users and LOCAL SERVICE (audiodg.exe) modify access to live_state.bin so telemetry works.
    run_icacls(PROGRAM_DATA_DIR, &["*S-1-5-32-545:(OI)(CI)(M)", "*S-1-5-19:(OI)(CI)(M)"])?;
    run_icacls(SHARED_STATE_PATH, &["*S-1-5-32-545:(M)", "*S-1-5-19:(M)"])?;

    // Replace DLL safely: Windows allows renaming a DLL even while audiodg.exe still maps it.
    let _ = std::fs::remove_file(OLD_DLL_PATH);
    if Path::new(INSTALLED_DLL_PATH).exists() {
        let _ = std::fs::rename(INSTALLED_DLL_PATH, OLD_DLL_PATH);
    }
    if std::fs::copy(&source_dll, INSTALLED_DLL_PATH).is_err() {
        let _ = stop_audiosrv();
        std::thread::sleep(std::time::Duration::from_millis(800));
        let _ = std::fs::rename(INSTALLED_DLL_PATH, OLD_DLL_PATH);
        std::fs::copy(&source_dll, INSTALLED_DLL_PATH).with_context(|| {
            format!(
                "Failed to copy {} to {INSTALLED_DLL_PATH}",
                source_dll.display()
            )
        })?;
    }
    // Copy Surround51.exe beside the installed DLL so our silent SYSTEM wake-recovery task works
    // even if the user later moves their portable folder.
    if let Ok(cur_exe) = std::env::current_exe()
        && cur_exe != Path::new(INSTALLED_EXE_PATH)
    {
        let _ = std::fs::remove_file(OLD_EXE_PATH);
        if Path::new(INSTALLED_EXE_PATH).exists() {
            let _ = std::fs::rename(INSTALLED_EXE_PATH, OLD_EXE_PATH);
        }
        let _ = std::fs::copy(&cur_exe, INSTALLED_EXE_PATH);
        let _ = std::fs::remove_file(OLD_EXE_PATH);
    }
    run_icacls(INSTALL_DIR, &["*S-1-5-32-545:(OI)(CI)(RX)", "*S-1-5-19:(OI)(CI)(RX)"])?;

    // Register COM InprocServer32.
    let clsid_root = format!(r"SOFTWARE\Classes\CLSID\{APO_CLSID_STR}");
    write_reg_sz(HKEY_LOCAL_MACHINE, &clsid_root, "", "Surround 5.1 Audio Engine")?;
    let inproc = format!(r"{clsid_root}\InprocServer32");
    write_reg_sz(HKEY_LOCAL_MACHINE, &inproc, "", INSTALLED_DLL_PATH)?;
    write_reg_sz(HKEY_LOCAL_MACHINE, &inproc, "ThreadingModel", "Both")?;

    // Register Windows Audio Engine APO metadata.
    let apo_key = format!(r"SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\{APO_CLSID_STR}");
    write_reg_sz(HKEY_LOCAL_MACHINE, &apo_key, "FriendlyName", "Surround 5.1 Audio Engine")?;
    write_reg_sz(
        HKEY_LOCAL_MACHINE,
        &apo_key,
        "Copyright",
        "Copyright (c) 2026 Mohamed-Moslem-Allouch",
    )?;
    write_reg_dword(HKEY_LOCAL_MACHINE, &apo_key, "MajorVersion", 0)?;
    write_reg_dword(HKEY_LOCAL_MACHINE, &apo_key, "MinorVersion", 2)?;
    // APO_FLAG_INPLACE | SAMPLESPERFRAME_MUST_MATCH | FRAMESPERSECOND_MUST_MATCH | BITSPERSAMPLE_MUST_MATCH
    write_reg_dword(HKEY_LOCAL_MACHINE, &apo_key, "Flags", 15)?;
    write_reg_dword(HKEY_LOCAL_MACHINE, &apo_key, "MinInputConnections", 1)?;
    write_reg_dword(HKEY_LOCAL_MACHINE, &apo_key, "MaxInputConnections", 1)?;
    write_reg_dword(HKEY_LOCAL_MACHINE, &apo_key, "MinOutputConnections", 1)?;
    write_reg_dword(HKEY_LOCAL_MACHINE, &apo_key, "MaxOutputConnections", 1)?;
    write_reg_dword(HKEY_LOCAL_MACHINE, &apo_key, "MaxInstances", u32::MAX)?;

    let iids = apo_interface_iids();
    write_reg_dword(HKEY_LOCAL_MACHINE, &apo_key, "NumAPOInterfaces", iids.len() as u32)?;
    for (idx, iid) in iids.iter().enumerate() {
        write_reg_sz(
            HKEY_LOCAL_MACHINE,
            &apo_key,
            &format!("APOInterface{idx}"),
            &format_guid(iid),
        )?;
    }

    // Grant Administrators write access to this endpoint's FxProperties key and chain our APO.
    let fx_subkey = format!(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render\{guid}\FxProperties"
    );
    grant_admin_access_to_reg_key(&format!(r"MACHINE\{fx_subkey}"))?;

    // Clean any previous EFX (,15) entry first, then attach cleanly to MFX (,14) pure float32 stage.
    if let Some(mut efx) = read_multi_sz(HKEY_LOCAL_MACHINE, &fx_subkey, COMPOSITE_EFX_VALUE)
        && efx.iter().any(|s| s.eq_ignore_ascii_case(APO_CLSID_STR))
    {
        efx.retain(|s| !s.eq_ignore_ascii_case(APO_CLSID_STR));
        let _ = write_multi_sz(HKEY_LOCAL_MACHINE, &fx_subkey, COMPOSITE_EFX_VALUE, &efx);
    }

    let mut current = read_multi_sz(HKEY_LOCAL_MACHINE, &fx_subkey, COMPOSITE_MFX_VALUE)
        .unwrap_or_default();

    if !Path::new(BACKUP_FILE).exists() {
        let backup = FxBackup {
            endpoint_guid: guid.to_owned(),
            original_efx_clsids: current.clone(),
        };
        if let Ok(json) = serde_json::to_vec_pretty(&backup) {
            let _ = std::fs::write(BACKUP_FILE, json);
        }
    }

    // Place Surround 5.1 first in MFX so Auto 5.1 sees raw Windows mixer channels before vendor MFX dither.
    current.retain(|s| !s.eq_ignore_ascii_case(APO_CLSID_STR));
    current.insert(0, APO_CLSID_STR.to_owned());
    write_multi_sz(HKEY_LOCAL_MACHINE, &fx_subkey, COMPOSITE_MFX_VALUE, &current)?;

    // Register a silent SYSTEM wake-recovery task so Sleep / Hibernate automatically re-engages
    // our 5.1 APO on Realtek / Windows Audio without requiring a UAC prompt or manual Update Engine.
    if let Err(e) = install_wake_recovery_task() {
        log::warn!("Could not register sleep/wake recovery task: {e:#}");
    }

    restart_audiosrv()?;
    let _ = std::fs::remove_file(OLD_DLL_PATH);
    Ok(())
}

/// Returns `true` if the `SYSTEM` wake-recovery task already ran within the last 18 seconds.
pub fn wake_recovery_ran_recently() -> bool {
    std::fs::metadata(WAKE_COOLDOWN_FILE)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|d| d < Duration::from_secs(18))
}

/// Runs silently as `NT AUTHORITY\SYSTEM` via Windows Task Scheduler when the PC wakes from
/// Sleep or Hibernate: waits for Realtek/HDAudio codec D3->D0 resume, verifies our MFX entry
/// is intact, refreshes `Audiosrv`, and bounces the speaker layout (`5.1 -> 7.1 -> 5.1`) via
/// `IPolicyConfig` so Realtek's hardware codec re-programs all 5.1 analog jacks automatically.
pub fn recover_after_wake() -> Result<()> {
    // Deduplicate back-to-back Kernel-Power 107 + Power-Troubleshooter 1 wake events.
    if let Ok(meta) = std::fs::metadata(WAKE_COOLDOWN_FILE)
        && let Ok(modified) = meta.modified()
        && let Ok(elapsed) = SystemTime::now().duration_since(modified)
        && elapsed < Duration::from_secs(12)
    {
        return Ok(());
    }
    let _ = std::fs::create_dir_all(PROGRAM_DATA_DIR);
    let _ = std::fs::write(WAKE_COOLDOWN_FILE, b"wake");

    // Allow Realtek UAD/HDAudio jack-sense & retasking (~3-4 s after wake) to settle first.
    std::thread::sleep(Duration::from_secs(4));

    // Ensure our APO CLSID is still installed and first in MFX on the configured endpoint.
    let mut target_guid: Option<String> = None;
    if let Ok(bytes) = std::fs::read(BACKUP_FILE)
        && let Ok(backup) = serde_json::from_slice::<FxBackup>(&bytes)
        && !backup.endpoint_guid.is_empty()
    {
        let fx_subkey = format!(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render\{}\FxProperties",
            backup.endpoint_guid
        );
        let mut current =
            read_multi_sz(HKEY_LOCAL_MACHINE, &fx_subkey, COMPOSITE_MFX_VALUE).unwrap_or_default();
        let already_first = current
            .first()
            .is_some_and(|s| s.eq_ignore_ascii_case(APO_CLSID_STR));
        if !already_first {
            let _ = grant_admin_access_to_reg_key(&format!(r"MACHINE\{fx_subkey}"));
            current.retain(|s| !s.eq_ignore_ascii_case(APO_CLSID_STR));
            current.insert(0, APO_CLSID_STR.to_owned());
            let _ = write_multi_sz(HKEY_LOCAL_MACHINE, &fx_subkey, COMPOSITE_MFX_VALUE, &current);
        }
        target_guid = Some(backup.endpoint_guid);
    }

    if Path::new(SHARED_STATE_PATH).exists() {
        let _ = run_icacls(
            SHARED_STATE_PATH,
            &["*S-1-5-32-545:(M)", "*S-1-5-19:(M)"],
        );
    }

    restart_audiosrv()?;

    // Give Audiosrv + Realtek endpoint ~1.5 s to finish initializing, then bounce the speaker
    // channel mask (`5.1 -> 7.1 -> 5.1`) so Realtek's hardware codec re-arms all 5.1 jacks.
    if let Some(guid) = target_guid {
        std::thread::sleep(Duration::from_millis(1500));
        if let Err(e) = crate::policy_config::reprogram_speaker_layout(&guid) {
            log::warn!("Speaker layout bounce after wake failed: {e:#}");
        }
    }

    let _ = std::fs::write(WAKE_COOLDOWN_FILE, b"done");
    Ok(())
}

/// Cleanly removes our APO from the endpoint's EFX chain and restores original Realtek state.
pub fn uninstall_from_endpoint(endpoint_id: &str) -> Result<()> {
    let _ = remove_wake_recovery_task();
    let guid = endpoint_guid(endpoint_id);
    if !guid.is_empty() {
        let fx_subkey = format!(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render\{guid}\FxProperties"
        );
        let _ = grant_admin_access_to_reg_key(&format!(r"MACHINE\{fx_subkey}"));
        for val_name in [COMPOSITE_MFX_VALUE, COMPOSITE_EFX_VALUE] {
            if let Some(mut list) = read_multi_sz(HKEY_LOCAL_MACHINE, &fx_subkey, val_name)
                && list.iter().any(|s| s.eq_ignore_ascii_case(APO_CLSID_STR))
            {
                list.retain(|s| !s.eq_ignore_ascii_case(APO_CLSID_STR));
                let _ = write_multi_sz(HKEY_LOCAL_MACHINE, &fx_subkey, val_name, &list);
            }
        }
    }

    let _ = delete_reg_tree(
        HKEY_LOCAL_MACHINE,
        &format!(r"SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\{APO_CLSID_STR}"),
    );
    let _ = delete_reg_tree(
        HKEY_LOCAL_MACHINE,
        &format!(r"SOFTWARE\Classes\CLSID\{APO_CLSID_STR}"),
    );

    let _ = restart_audiosrv();
    let _ = std::fs::remove_file(INSTALLED_DLL_PATH);
    let _ = std::fs::remove_file(OLD_DLL_PATH);
    let _ = std::fs::remove_file(WAKE_COOLDOWN_FILE);
    if std::env::current_exe().ok().as_deref() != Some(Path::new(INSTALLED_EXE_PATH)) {
        let _ = std::fs::remove_file(INSTALLED_EXE_PATH);
        let _ = std::fs::remove_file(OLD_EXE_PATH);
    }
    Ok(())
}

fn install_wake_recovery_task() -> Result<()> {
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Author>Mohamed-Moslem-Allouch</Author>
    <Description>Automatically re-engages Surround 5.1 audio engine after Windows sleep or hibernate.</Description>
  </RegistrationInfo>
  <Triggers>
    <EventTrigger>
      <Enabled>true</Enabled>
      <Subscription>&lt;QueryList&gt;&lt;Query Id="0" Path="System"&gt;&lt;Select Path="System"&gt;*[System[Provider[@Name='Microsoft-Windows-Power-Troubleshooter'] and EventID=1]]&lt;/Select&gt;&lt;/Query&gt;&lt;/QueryList&gt;</Subscription>
    </EventTrigger>
    <EventTrigger>
      <Enabled>true</Enabled>
      <Subscription>&lt;QueryList&gt;&lt;Query Id="0" Path="System"&gt;&lt;Select Path="System"&gt;*[System[Provider[@Name='Microsoft-Windows-Kernel-Power'] and (EventID=107 or EventID=507)]]&lt;/Select&gt;&lt;/Query&gt;&lt;/QueryList&gt;</Subscription>
    </EventTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>S-1-5-18</UserId>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>true</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT2M</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{INSTALLED_EXE_PATH}</Command>
      <Arguments>--wake-recover</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    );

    let xml_path = PathBuf::from(PROGRAM_DATA_DIR).join("wake_task.xml");
    // Task Scheduler XML expects UTF-16LE with BOM.
    let mut utf16_bytes = Vec::with_capacity(2 + xml.len() * 2);
    utf16_bytes.extend_from_slice(&[0xFF, 0xFE]);
    for unit in xml.encode_utf16() {
        utf16_bytes.extend_from_slice(&unit.to_le_bytes());
    }
    std::fs::write(&xml_path, utf16_bytes).context("Failed to write wake task XML")?;

    let status = silent_cmd("schtasks")
        .args([
            "/Create",
            "/TN",
            WAKE_TASK_NAME,
            "/XML",
            &xml_path.to_string_lossy(),
            "/F",
        ])
        .status()
        .context("Failed to invoke schtasks")?;
    let _ = std::fs::remove_file(&xml_path);
    if !status.success() {
        bail!("schtasks /Create failed for {WAKE_TASK_NAME}");
    }
    Ok(())
}

fn remove_wake_recovery_task() -> Result<()> {
    let _ = silent_cmd("schtasks")
        .args(["/Delete", "/TN", WAKE_TASK_NAME, "/F"])
        .status();
    Ok(())
}

fn locate_source_dll() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("Could not locate Surround51.exe")?;
    let exe_dir = exe.parent().unwrap_or_else(|| Path::new("."));
    let candidates = [
        exe_dir.join("surround51_apo.dll"),
        exe_dir.join("target").join("release").join("surround51_apo.dll"),
        PathBuf::from(INSTALLED_DLL_PATH),
    ];
    candidates
        .into_iter()
        .find(|p| p.exists())
        .context("surround51_apo.dll was not found beside Surround51.exe")
}

fn run_icacls(path: &str, grants: &[&str]) -> Result<()> {
    let mut cmd = silent_cmd("icacls");
    cmd.arg(path);
    for g in grants {
        cmd.arg("/grant").arg(g);
    }
    cmd.arg("/Q");
    let status = cmd.status().context("Failed to execute icacls")?;
    if !status.success() {
        bail!("icacls failed for {path}");
    }
    Ok(())
}

fn stop_audiosrv() -> Result<()> {
    let _ = silent_cmd("net").args(["stop", "Audiosrv", "/y"]).status();
    Ok(())
}

fn restart_audiosrv() -> Result<()> {
    let _ = silent_cmd("net").args(["stop", "Audiosrv", "/y"]).status();
    let _ = silent_cmd("net").args(["start", "AudioEndpointBuilder"]).status();
    let status = silent_cmd("net")
        .args(["start", "Audiosrv"])
        .status()
        .context("Failed to restart Windows Audio service")?;
    if !status.success() {
        bail!("Windows Audio service did not restart cleanly");
    }
    Ok(())
}

/// Takes ownership and grants BUILTIN\Administrators full access to a TrustedInstaller-owned
/// `MMDevices\...\FxProperties` registry key using documented Win32 security APIs.
fn grant_admin_access_to_reg_key(object_name: &str) -> Result<()> {
    enable_privilege("SeTakeOwnershipPrivilege")?;
    enable_privilege("SeRestorePrivilege")?;

    let nt_auth = SID_IDENTIFIER_AUTHORITY {
        Value: [0, 0, 0, 0, 0, 5],
    };
    let mut admin_sid = PSID::default();
    unsafe {
        AllocateAndInitializeSid(
            &raw const nt_auth,
            2,
            32,  // SECURITY_BUILTIN_DOMAIN_RID
            544, // DOMAIN_ALIAS_RID_ADMINS
            0,
            0,
            0,
            0,
            0,
            0,
            &mut admin_sid,
        )
        .context("AllocateAndInitializeSid failed")?;
    }

    let mut name_w = to_wide(object_name);

    // 1) Set owner to Administrators so we can update the DACL.
    let res1 = unsafe {
        SetNamedSecurityInfoW(
            PWSTR(name_w.as_mut_ptr()),
            SE_REGISTRY_KEY,
            OWNER_SECURITY_INFORMATION,
            Some(admin_sid),
            None,
            None,
            None,
        )
    };
    if res1.is_err() {
        unsafe {
            FreeSid(admin_sid);
        }
        bail!("SetNamedSecurityInfoW(OWNER) failed: {:?}", res1);
    }

    // 2) Merge Administrators KEY_ALL_ACCESS into the EXISTING DACL so SYSTEM / LOCAL SERVICE /
    //    TrustedInstaller permissions stay 100% intact.
    let mut old_dacl: *mut ACL = std::ptr::null_mut();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let get_res = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(name_w.as_ptr()),
            SE_REGISTRY_KEY,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut old_dacl),
            None,
            &mut sd,
        )
    };
    if get_res.is_err() {
        unsafe {
            FreeSid(admin_sid);
        }
        bail!("GetNamedSecurityInfoW(DACL) failed: {:?}", get_res);
    }

    let ea = EXPLICIT_ACCESS_W {
        grfAccessPermissions: 0x000F_003F, // KEY_ALL_ACCESS
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: NO_INHERITANCE,
        Trustee: TRUSTEE_W {
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
            ptstrName: PWSTR(admin_sid.0 as *mut u16),
            ..Default::default()
        },
    };

    let mut new_dacl: *mut ACL = std::ptr::null_mut();
    let res2 = unsafe { SetEntriesInAclW(Some(&[ea]), Some(old_dacl), &mut new_dacl) };
    if res2.is_ok() && !new_dacl.is_null() {
        let _ = unsafe {
            SetNamedSecurityInfoW(
                PWSTR(name_w.as_mut_ptr()),
                SE_REGISTRY_KEY,
                DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(new_dacl),
                None,
            )
        };
        unsafe {
            let _ = LocalFree(Some(HLOCAL(new_dacl as *mut _)));
        }
    }

    unsafe {
        if !sd.0.is_null() {
            let _ = LocalFree(Some(HLOCAL(sd.0)));
        }
        FreeSid(admin_sid);
    }
    Ok(())
}

fn enable_privilege(priv_name: &str) -> Result<()> {
    let mut token = HANDLE::default();
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
        .context("OpenProcessToken failed")?;
    }
    let mut luid = LUID::default();
    let wide = to_wide(priv_name);
    let ok = unsafe { LookupPrivilegeValueW(PCWSTR::null(), PCWSTR(wide.as_ptr()), &mut luid) };
    if ok.is_ok() {
        let mut tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            ..Default::default()
        };
        tp.Privileges[0].Luid = luid;
        tp.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
        unsafe {
            let _ = AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None);
        }
    }
    unsafe {
        let _ = CloseHandle(token);
    }
    Ok(())
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn format_guid(g: &GUID) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7],
    )
}

fn reg_key_exists(root: HKEY, subkey: &str) -> bool {
    let sub = to_wide(subkey);
    let mut hk = HKEY::default();
    unsafe {
        if RegOpenKeyExW(root, PCWSTR(sub.as_ptr()), Some(0), KEY_READ, &mut hk).is_ok() {
            let _ = RegCloseKey(hk);
            true
        } else {
            false
        }
    }
}

fn write_reg_sz(root: HKEY, subkey: &str, name: &str, value: &str) -> Result<()> {
    let sub = to_wide(subkey);
    let mut hk = HKEY::default();
    unsafe {
        RegCreateKeyExW(
            root,
            PCWSTR(sub.as_ptr()),
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hk,
            None,
        )
        .ok()
        .with_context(|| format!("Failed to create/open {subkey}"))?;

        let name_w = to_wide(name);
        let name_ptr = if name.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(name_w.as_ptr())
        };
        let val_w = to_wide(value);
        let bytes = std::slice::from_raw_parts(val_w.as_ptr() as *const u8, val_w.len() * 2);
        let res = RegSetValueExW(hk, name_ptr, Some(0), REG_SZ, Some(bytes))
            .ok()
            .with_context(|| format!("Failed to write REG_SZ {name} in {subkey}"));
        let _ = RegCloseKey(hk);
        res
    }
}

fn write_reg_dword(root: HKEY, subkey: &str, name: &str, value: u32) -> Result<()> {
    let sub = to_wide(subkey);
    let mut hk = HKEY::default();
    unsafe {
        RegCreateKeyExW(
            root,
            PCWSTR(sub.as_ptr()),
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hk,
            None,
        )
        .ok()
        .with_context(|| format!("Failed to create/open {subkey}"))?;

        let name_w = to_wide(name);
        let bytes = value.to_le_bytes();
        let res = RegSetValueExW(hk, PCWSTR(name_w.as_ptr()), Some(0), REG_DWORD, Some(&bytes))
            .ok()
            .with_context(|| format!("Failed to write REG_DWORD {name} in {subkey}"));
        let _ = RegCloseKey(hk);
        res
    }
}

fn read_multi_sz(root: HKEY, subkey: &str, name: &str) -> Option<Vec<String>> {
    let sub = to_wide(subkey);
    let name_w = to_wide(name);
    let mut hk = HKEY::default();
    unsafe {
        RegOpenKeyExW(root, PCWSTR(sub.as_ptr()), Some(0), KEY_READ, &mut hk).ok().ok()?;
        let mut size = 0u32;
        let query = RegQueryValueExW(hk, PCWSTR(name_w.as_ptr()), None, None, None, Some(&mut size));
        if query.is_err() || size < 2 {
            let _ = RegCloseKey(hk);
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let query2 = RegQueryValueExW(
            hk,
            PCWSTR(name_w.as_ptr()),
            None,
            None,
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        );
        let _ = RegCloseKey(hk);
        query2.ok().ok()?;
        let units: Vec<u16> = buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let list: Vec<String> = units
            .split(|&u| u == 0)
            .filter(|s| !s.is_empty())
            .map(String::from_utf16_lossy)
            .collect();
        Some(list)
    }
}

fn write_multi_sz(root: HKEY, subkey: &str, name: &str, values: &[String]) -> Result<()> {
    let sub = to_wide(subkey);
    let name_w = to_wide(name);
    let mut hk = HKEY::default();
    unsafe {
        RegOpenKeyExW(root, PCWSTR(sub.as_ptr()), Some(0), KEY_SET_VALUE, &mut hk)
            .ok()
            .with_context(|| format!("Failed to open {subkey} for writing"))?;
        let mut units: Vec<u16> = Vec::new();
        for s in values {
            units.extend(s.encode_utf16());
            units.push(0);
        }
        if units.is_empty() {
            units.push(0);
        }
        units.push(0);
        let bytes = std::slice::from_raw_parts(units.as_ptr() as *const u8, units.len() * 2);
        let res = RegSetValueExW(
            hk,
            PCWSTR(name_w.as_ptr()),
            Some(0),
            REG_MULTI_SZ,
            Some(bytes),
        )
        .ok()
        .with_context(|| format!("Failed to write REG_MULTI_SZ {name}"));
        let _ = RegCloseKey(hk);
        res
    }
}

fn delete_reg_tree(root: HKEY, subkey: &str) -> Result<()> {
    let sub = to_wide(subkey);
    unsafe {
        let _ = RegDeleteTreeW(root, PCWSTR(sub.as_ptr()));
    }
    Ok(())
}
