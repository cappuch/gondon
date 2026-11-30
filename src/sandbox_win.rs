//! Windows shell sandbox, built from stock Win32 primitives (no admin rights, no drivers):
//!
//! - **Low-integrity restricted token.** Every privilege except SeChangeNotify is stripped and the
//!   Administrators group is deny-only. Mandatory integrity control then forbids writes to anything
//!   not labelled Low, which includes the user profile, Program Files, the registry outside LocalLow,
//!   and every medium-integrity process (no injection, no input to their windows).
//! - **The workspace is labelled Low** (`S:(ML;OICI;NW;;;LW)`, inherited by everything created in it),
//!   so the workspace, and `TEMP`/`TMP` pointed inside it, is the only place the command can write.
//! - **Job object**: the whole process tree lives in one job with kill-on-close, no breakaway, and
//!   UI limits (no clipboard, desktop switching, global atoms, shutdown, or system settings).
//!   When the launcher dies, for any reason including a timeout kill, everything it started dies too.
//!
//! The shell tool runs `gondon.exe __sandbox <program> <args…>` as the child (the same pattern as
//! `sandbox-exec`/`bwrap` on Unix): pipes, cwd and the scrubbed env pass straight through to the
//! sandboxed process.
//!
//! Network is not filtered (that needs AppContainer or firewall rules, which require admin rights).

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT,
    SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACL, CreateRestrictedToken, CreateWellKnownSid, DISABLE_MAX_PRIVILEGE, GetLengthSid,
    GetSecurityDescriptorSacl, LABEL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, SetTokenInformation, TOKEN_ADJUST_DEFAULT,
    TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel,
    WinBuiltinAdministratorsSid, WinLowLabelSid,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_UI_RESTRICTIONS,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicUIRestrictions,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CreateProcessAsUserW, GetCurrentProcess,
    GetExitCodeProcess, INFINITE, OpenProcessToken, PROCESS_INFORMATION, ResumeThread,
    STARTF_USESTDHANDLES, STARTUPINFOW, TerminateProcess, WaitForSingleObject,
};

const SE_GROUP_INTEGRITY: u32 = 0x20;
const SE_GROUP_USE_FOR_DENY_ONLY: u32 = 0x10;
/// Desktop, display settings, ExitWindows, global atoms, USER handles, clipboard read/write, SystemParametersInfo.
const JOB_OBJECT_UILIMIT_ALL: u32 = 0x1FF;

/// Name reported in the shell tool's `sandbox` field.
pub const NAME: &str = "job+low-integrity";
/// Hidden subcommand that turns this executable into the sandbox launcher.
pub const LAUNCHER_ARG: &str = "__sandbox";

/// Runs before `main` (CRT static initializer) in every binary built from this crate, including the
/// test harness, so `current_exe() __sandbox …` always reaches the launcher.
#[used]
#[unsafe(link_section = ".CRT$XCU")]
static LAUNCHER_HOOK: extern "C" fn() = launcher_hook;

extern "C" fn launcher_hook() {
    let mut args = std::env::args();
    if args.nth(1).as_deref() == Some(LAUNCHER_ARG) {
        let rest: Vec<String> = args.collect();
        std::process::exit(launch(&rest).unwrap_or_else(|e| {
            eprintln!("gondon sandbox: {e}");
            126
        }));
    }
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

fn last_error(what: &str) -> std::io::Error {
    let code = unsafe { GetLastError() };
    std::io::Error::other(format!(
        "{what} failed: {}",
        std::io::Error::from_raw_os_error(code as i32)
    ))
}

/// Owns a Win32 handle.
struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// Labels `dir` (and, through inheritance, everything in and later created under it) Low integrity,
/// making it writable by sandboxed processes. Idempotent; the caller runs it once per workspace.
pub fn prepare(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let sddl = wide(OsStr::new("S:(ML;OICI;NW;;;LW)"));
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            null_mut(),
        )
    } == 0
    {
        return Err(last_error(
            "ConvertStringSecurityDescriptorToSecurityDescriptorW",
        ));
    }
    let (mut present, mut defaulted) = (0, 0);
    let mut sacl: *mut ACL = null_mut();
    let ok = unsafe { GetSecurityDescriptorSacl(sd, &mut present, &mut sacl, &mut defaulted) };
    let path = wide(dir.as_os_str());
    let res = if ok == 0 {
        Err(last_error("GetSecurityDescriptorSacl"))
    } else {
        // Applies the label and propagates it to existing children.
        let err = unsafe {
            SetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                LABEL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                null(),
                sacl,
            )
        };
        if err == 0 {
            Ok(())
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "labelling {} low-integrity failed: {}",
                    dir.display(),
                    std::io::Error::from_raw_os_error(err as i32)
                ),
            ))
        }
    };
    unsafe { LocalFree(sd as _) };
    res
}

/// Restricted copy of this process's token: no privileges, Administrators deny-only, Low integrity.
fn restricted_token() -> std::io::Result<Handle> {
    let mut own: HANDLE = null_mut();
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT,
            &mut own,
        )
    } == 0
    {
        return Err(last_error("OpenProcessToken"));
    }
    let own = Handle(own);

    let mut admins = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut len = SECURITY_MAX_SID_SIZE;
    if unsafe {
        CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            null_mut(),
            admins.as_mut_ptr().cast(),
            &mut len,
        )
    } == 0
    {
        return Err(last_error("CreateWellKnownSid(Administrators)"));
    }
    let disable = [SID_AND_ATTRIBUTES {
        Sid: admins.as_mut_ptr().cast(),
        Attributes: SE_GROUP_USE_FOR_DENY_ONLY,
    }];
    let mut token: HANDLE = null_mut();
    if unsafe {
        CreateRestrictedToken(
            own.0,
            DISABLE_MAX_PRIVILEGE,
            1,
            disable.as_ptr(),
            0,
            null(),
            0,
            null(),
            &mut token,
        )
    } == 0
    {
        return Err(last_error("CreateRestrictedToken"));
    }
    let token = Handle(token);

    let mut low = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut len = SECURITY_MAX_SID_SIZE;
    if unsafe {
        CreateWellKnownSid(
            WinLowLabelSid,
            null_mut(),
            low.as_mut_ptr().cast(),
            &mut len,
        )
    } == 0
    {
        return Err(last_error("CreateWellKnownSid(LowLabel)"));
    }
    let label = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES {
            Sid: low.as_mut_ptr().cast(),
            Attributes: SE_GROUP_INTEGRITY,
        },
    };
    let size = std::mem::size_of::<TOKEN_MANDATORY_LABEL>() as u32
        + unsafe { GetLengthSid(low.as_mut_ptr().cast()) };
    if unsafe {
        SetTokenInformation(
            token.0,
            TokenIntegrityLevel,
            (&label as *const TOKEN_MANDATORY_LABEL).cast(),
            size,
        )
    } == 0
    {
        return Err(last_error("SetTokenInformation(IntegrityLevel)"));
    }
    Ok(token)
}

fn job() -> std::io::Result<Handle> {
    let job = Handle(unsafe { CreateJobObjectW(null(), null()) });
    if job.0.is_null() {
        return Err(last_error("CreateJobObjectW"));
    }
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    // No JOB_OBJECT_LIMIT_BREAKAWAY_OK: descendants cannot leave the job.
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
    if unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of_val(&limits) as u32,
        )
    } == 0
    {
        return Err(last_error("SetInformationJobObject(limits)"));
    }
    let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
        UIRestrictionsClass: JOB_OBJECT_UILIMIT_ALL as _,
    };
    if unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectBasicUIRestrictions,
            (&ui as *const JOBOBJECT_BASIC_UI_RESTRICTIONS).cast(),
            std::mem::size_of_val(&ui) as u32,
        )
    } == 0
    {
        return Err(last_error("SetInformationJobObject(ui)"));
    }
    Ok(job)
}

/// Quotes one argument for `CommandLineToArgvW`/MSVCRT parsing.
fn quote(arg: &str, out: &mut String) {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']) {
        out.push_str(arg);
        return;
    }
    out.push('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
}

fn command_line(args: &[String]) -> String {
    let mut s = String::new();
    for (i, a) in args.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        quote(a, &mut s);
    }
    s
}

/// Launcher entry point (`gondon __sandbox <program> <args…>`): runs the command inside the sandbox
/// with this process's stdio, cwd and env, waits, and returns its exit code.
pub fn launch(args: &[String]) -> std::io::Result<i32> {
    let program = args
        .first()
        .ok_or_else(|| std::io::Error::other("no command given"))?;
    let token = restricted_token()?;
    let job = job()?;

    let app = wide(OsStr::new(program));
    let mut cmdline = wide(OsStr::new(&command_line(args)));
    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    si.dwFlags = STARTF_USESTDHANDLES;
    unsafe {
        si.hStdInput = GetStdHandle(STD_INPUT_HANDLE);
        si.hStdOutput = GetStdHandle(STD_OUTPUT_HANDLE);
        si.hStdError = GetStdHandle(STD_ERROR_HANDLE);
    }
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // A restricted copy of the caller's own token needs no SeAssignPrimaryToken privilege.
    // Suspended until it is inside the job, so it cannot spawn anything outside it first.
    if unsafe {
        CreateProcessAsUserW(
            token.0,
            app.as_ptr(),
            cmdline.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_SUSPENDED | CREATE_NO_WINDOW,
            null(),
            null(),
            &si,
            &mut pi,
        )
    } == 0
    {
        return Err(last_error(&format!("CreateProcessAsUserW({program})")));
    }
    let (process, thread) = (Handle(pi.hProcess), Handle(pi.hThread));
    if unsafe { AssignProcessToJobObject(job.0, process.0) } == 0 {
        let e = last_error("AssignProcessToJobObject");
        unsafe { TerminateProcess(process.0, 1) };
        return Err(e);
    }
    unsafe { ResumeThread(thread.0) };
    drop(thread);
    unsafe { WaitForSingleObject(process.0, INFINITE) };
    let mut code = 1u32;
    unsafe { GetExitCodeProcess(process.0, &mut code) };
    // `job` drops here: kill-on-close takes down anything the command left running.
    Ok(code as i32)
}

#[cfg(test)]
mod tests {
    #[test]
    fn quoting_round_trips_msvcrt_rules() {
        let line = super::command_line(&[
            "C:\\Program Files\\Git\\bin\\sh.exe".into(),
            "-c".into(),
            r#"echo "a b" \"x\" C:\dir\ end\"#.into(),
            "".into(),
        ]);
        assert_eq!(
            line,
            r#""C:\Program Files\Git\bin\sh.exe" -c "echo \"a b\" \\\"x\\\" C:\dir\ end\\" """#
        );
    }
}
