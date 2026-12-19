//! Windows: start a tool with administrator rights (the UAC prompt). An elevated process's
//! output cannot be piped back, so the tool writes its events to a file the app follows.

/// Quote one argument the way `CommandLineToArgvW` (and Rust's own argument parsing) reads it.
pub fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '\n', '\u{b}', '"']) {
        return a.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for c in a.chars() {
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
    out
}

pub fn command_line(args: &[String]) -> String {
    args.iter()
        .map(|a| quote_arg(a))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A started elevated process.
#[cfg(windows)]
pub struct Elevated(usize);

#[cfg(windows)]
impl Elevated {
    /// Its exit code once it has ended.
    pub fn exit_code(&self) -> Option<u32> {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
        let h = self.0 as windows_sys::Win32::Foundation::HANDLE;
        // SAFETY: a process handle we own.
        unsafe {
            if WaitForSingleObject(h, 0) != WAIT_OBJECT_0 {
                return None;
            }
            let mut code = 0u32;
            (GetExitCodeProcess(h, &mut code) != 0).then_some(code)
        }
    }
}

#[cfg(windows)]
impl Drop for Elevated {
    /// A helper still running when this is dropped (the job was cancelled) is stopped, as the
    /// app's other tools are (kill_on_drop). Changes it started in other processes (Windows'
    /// own Resize-Partition) finish on their own.
    fn drop(&mut self) {
        let running = self.exit_code().is_none();
        // SAFETY: the process handle we own; terminated at most, then closed once.
        unsafe {
            if running {
                windows_sys::Win32::System::Threading::TerminateProcess(self.0 as _, 1);
            }
            windows_sys::Win32::Foundation::CloseHandle(self.0 as _);
        }
    }
}

/// Start `program` elevated, hidden. `Err` says why (the prompt was declined, …).
#[cfg(windows)]
pub fn start(program: &std::path::Path, args: &[String]) -> Result<Elevated, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::ERROR_CANCELLED;
    use windows_sys::Win32::UI::Shell::{
        SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
    let verb = wide("runas".as_ref());
    let file = wide(program.as_os_str());
    let params = wide(command_line(args).as_ref());
    // SAFETY: the struct is zeroed then filled; the strings outlive the call.
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ptr();
        info.nShow = SW_HIDE;
        if ShellExecuteExW(&mut info) == 0 {
            let e = std::io::Error::last_os_error();
            return Err(if e.raw_os_error() == Some(ERROR_CANCELLED as i32) {
                "Writing drives needs administrator permission, and it was not given.".into()
            } else {
                format!("could not start {}: {e}", program.display())
            });
        }
        if info.hProcess.is_null() {
            return Err(format!("{} did not start", program.display()));
        }
        Ok(Elevated(info.hProcess as usize))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_survive_windows_quoting() {
        assert_eq!(quote_arg("plain"), "plain");
        assert_eq!(quote_arg(r"C:\Program Files\x"), r#""C:\Program Files\x""#);
        assert_eq!(quote_arg(r"\\.\PhysicalDrive1"), r"\\.\PhysicalDrive1");
        assert_eq!(quote_arg(r"C:\a dir\"), r#""C:\a dir\\""#);
        assert_eq!(quote_arg(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote_arg(""), r#""""#);
        assert_eq!(
            command_line(&[
                "write".into(),
                "--image".into(),
                r"H:\hitch work\os.img".into()
            ]),
            r#"write --image "H:\hitch work\os.img""#
        );
    }
}
