use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    io::{Read, Write},
    path::Path,
    sync::{Mutex, mpsc::{self, Receiver, SyncSender, TryRecvError}},
    thread,
};
use studio_core::{StudioError, StudioResult};

fn failure(error: impl std::fmt::Display) -> StudioError {
    StudioError::new("terminal_error", format!("Terminal operation failed: {error}"))
}

pub fn validate_size(cols: u16, rows: u16) -> StudioResult<PtySize> {
    if !(2..=500).contains(&cols) || !(1..=200).contains(&rows) {
        return Err(StudioError::new("invalid_request", "Terminal size must be 2–500 columns and 1–200 rows."));
    }
    Ok(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
}

pub struct Terminal {
    master: Mutex<Box<dyn MasterPty + Send>>,
    child: Mutex<Box<dyn Child + Send + Sync>>,
    input: SyncSender<Vec<u8>>,
    output: Mutex<Receiver<Vec<u8>>>,
    #[cfg(windows)]
    job: crate::process::windows_job::Job,
    #[cfg(unix)]
    group: i32,
}

impl Terminal {
    pub fn start(root: &Path, cols: u16, rows: u16) -> StudioResult<(Self, String)> {
        let pair = native_pty_system().openpty(validate_size(cols, rows)?).map_err(failure)?;
        #[cfg(windows)]
        let shell = std::env::var_os("SystemRoot").map(std::path::PathBuf::from)
            .ok_or_else(|| failure("SystemRoot is missing"))?
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        #[cfg(unix)]
        let shell = std::path::PathBuf::from("/bin/bash");
        let mut command = CommandBuilder::new(&shell);
        #[cfg(windows)]
        command.args(["-NoLogo", "-NoProfile"]);
        #[cfg(unix)]
        command.args(["--noprofile", "--norc", "-i"]);
        command.cwd(root);
        command.env_clear();
        for key in ["SystemRoot", "WINDIR", "PATH", "TEMP", "TMP", "USERPROFILE", "HOME",
            "LANG", "LOCALAPPDATA", "APPDATA", "PROGRAMFILES", "ADESH_HOME"] {
            if let Some(value) = std::env::var_os(key) { command.env(key, value); }
        }
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        #[cfg(windows)]
        let job = crate::process::windows_job::Job::new().map_err(failure)?;
        let mut child = pair.slave.spawn_command(command).map_err(failure)?;
        #[cfg(windows)]
        {
            // Profiles are disabled, and no user input is accepted before containment.
            let assigned = child.as_raw_handle().ok_or_else(|| failure("Shell process handle is missing"))
                .and_then(|handle| job.assign(handle).map_err(failure));
            if let Err(error) = assigned { let _ = child.kill(); let _ = child.wait(); return Err(error); }
        }
        #[cfg(unix)]
        let group = child.process_id().ok_or_else(|| failure("Shell process ID is missing"))? as i32;
        drop(pair.slave);
        let setup = (|| {
            Ok::<_, StudioError>((pair.master.try_clone_reader().map_err(failure)?, pair.master.take_writer().map_err(failure)?))
        })();
        let (mut reader, mut writer) = match setup {
            Ok(handles) => handles,
            Err(error) => { let _ = child.kill(); let _ = child.wait(); return Err(error); }
        };
        // Bounded pipes apply backpressure rather than growing a renderer event queue.
        let (output_tx, output) = mpsc::sync_channel(16);
        let (input, input_rx) = mpsc::sync_channel::<Vec<u8>>(16);
        thread::spawn(move || {
            let mut buffer = [0; 8192];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => if output_tx.send(buffer[..count].to_vec()).is_err() { break; },
                }
            }
        });
        thread::spawn(move || {
            while let Ok(data) = input_rx.recv() {
                if writer.write_all(&data).and_then(|()| writer.flush()).is_err() { break; }
            }
        });
        Ok((Self {
            master: Mutex::new(pair.master), child: Mutex::new(child), input, output: Mutex::new(output),
            #[cfg(windows)] job,
            #[cfg(unix)] group,
        }, if cfg!(windows) { "PowerShell" } else { "Bash" }.into()))
    }

    pub fn write(&self, data: String) -> StudioResult<()> {
        if data.len() > 65536 { return Err(StudioError::new("invalid_request", "Terminal input is limited to 64 KiB per write.")); }
        self.input.try_send(data.into_bytes()).map_err(|_| StudioError::new("terminal_busy", "Terminal input is full or the shell has exited."))
    }

    pub fn resize(&self, cols: u16, rows: u16) -> StudioResult<()> {
        self.master.lock().map_err(failure)?.resize(validate_size(cols, rows)?).map_err(failure)
    }

    pub fn read(&self) -> StudioResult<(Vec<u8>, bool)> {
        // ConPTY keeps the output pipe open until the pseudoconsole closes, so
        // exit is taken from the shell process, checked before the final drain.
        let exited = self.child.lock().map_err(failure)?.try_wait().map_err(failure)?.is_some();
        let output = self.output.lock().map_err(failure)?;
        let mut data = Vec::new();
        let mut empty = false;
        while data.len() < 65536 {
            match output.try_recv() {
                Ok(chunk) => data.extend(chunk),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => { empty = true; break; }
            }
        }
        Ok((data, exited && empty))
    }

    pub fn stop(&self) {
        #[cfg(windows)]
        self.job.terminate();
        #[cfg(unix)]
        // SAFETY: this session's shell created this process group.
        unsafe { libc::kill(-self.group, libc::SIGKILL); }
        if let Ok(mut child) = self.child.lock() { let _ = child.kill(); }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) { self.stop(); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn rejects_invalid_terminal_sizes() {
        for (cols, rows) in [(0, 24), (501, 24), (80, 0), (80, 201)] {
            assert!(validate_size(cols, rows).is_err());
        }
        assert!(validate_size(500, 200).is_ok());
    }

    #[test]
    fn real_pty_accepts_input_resizes_and_exits() {
        let root = tempfile::tempdir().unwrap();
        let (terminal, _) = Terminal::start(root.path(), 80, 24).unwrap();
        terminal.resize(100, 30).unwrap();
        assert!(terminal.write("x".repeat(65537)).is_err());
        #[cfg(unix)]
        terminal.write("printf 'STUDIO_%s\\n' PTY_OK; exit\n".into()).unwrap();
        let start = Instant::now();
        let mut bytes = Vec::new();
        #[cfg(windows)]
        let mut answered_cursor_query = false;
        loop {
            let (data, exited) = terminal.read().unwrap();
            bytes.extend(data);
            #[cfg(windows)]
            if !answered_cursor_query && bytes.windows(4).any(|part| part == b"\x1b[6n") {
                terminal.write("\x1b[1;1R".into()).unwrap();
                terminal.write("Write-Output ('STUDIO_' + 'PTY_OK'); exit\r".into()).unwrap();
                answered_cursor_query = true;
            }
            if exited { break; }
            assert!(start.elapsed() < Duration::from_secs(15), "PTY did not exit: {}", String::from_utf8_lossy(&bytes));
            thread::sleep(Duration::from_millis(30));
        }
        assert!(String::from_utf8_lossy(&bytes).contains("STUDIO_PTY_OK"));
    }
}
