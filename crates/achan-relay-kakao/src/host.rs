//! The real machine. Nothing here knows a service or the name of a tool.
use super::*;
use std::{
    process::{Child, Command, Stdio},
    thread::sleep,
    time::Instant,
};

const LOOK: Duration = Duration::from_millis(100);
/// `PROC_UID_ONLY`, which libc does not name.
const OWN: u32 = 4;

/// Runs one tool and reads this user's process table.
pub struct Host {
    tool: PathBuf,
    start: Instant,
}

impl Host {
    /// The path of the service tool has no default.
    pub fn open(tool: &Path) -> Result<Self> {
        let exact = tool.is_absolute()
            && tool.to_str().is_some()
            && tool.canonicalize().is_ok_and(|real| real == tool)
            && fs::metadata(tool).is_ok_and(|file| file.is_file());
        if !exact {
            return Err(Error::Service);
        }
        Ok(Self {
            tool: tool.into(),
            start: Instant::now(),
        })
    }

    fn run(&self, args: &[&OsStr], limit: Duration) -> Result<i32> {
        let end = Instant::now() + limit;
        let child = Command::new(&self.tool)
            .args(args)
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Error::Service)?;
        code(child, end)
    }
}

/// The exit code of a tool that has ended by `end`.
fn code(mut child: Child, end: Instant) -> Result<i32> {
    loop {
        match child.try_wait() {
            // This look can itself come too late.
            Ok(Some(status)) if Instant::now() <= end => {
                return status.code().ok_or(Error::Service);
            }
            Ok(None) if Instant::now() < end => sleep(Duration::from_millis(5)),
            // Late or lost. What it did is unknown until the next look.
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Service);
            }
        }
    }
}

impl Machine for Host {
    fn uid(&self) -> u32 {
        // SAFETY: takes nothing and always succeeds.
        unsafe { libc::geteuid() }
    }

    fn tool(&self, args: &[&OsStr], limit: Duration) -> Result<i32> {
        self.run(args, limit)
    }

    fn processes(&self) -> Result<Vec<Process>> {
        let uid = self.uid();
        look(uid, pids(uid)?)
    }

    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn pause(&self) {
        sleep(LOOK);
    }
}

/// Read the processes that were just listed for `uid`.
fn look(uid: u32, listed: Vec<i32>) -> Result<Vec<Process>> {
    let mut found = Vec::new();
    // The new relay's program may be the one that runs this command, which
    // is not a relay.
    let own = std::process::id() as i32;
    for pid in listed.into_iter().filter(|pid| *pid != own) {
        let Some(info) = info(uid, pid)? else {
            continue;
        };
        // The longer of the two names. Both are cut at a fixed length.
        let [long, short] = [text(&info.pbi_name), text(&info.pbi_comm)];
        let process = Process {
            pid,
            start: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
            path: path(pid),
            name: if long.is_empty() { short } else { long },
        };
        // One that ended while it was read is not running.
        if process.path.is_some() || self::info(uid, pid)?.is_some() {
            found.push(process);
        }
    }
    Ok(found)
}

fn pids(uid: u32) -> Result<Vec<i32>> {
    let size = size_of::<i32>();
    let mut room = 1024;
    loop {
        let mut pids = vec![0i32; room];
        let bytes = i32::try_from(room * size).map_err(|_| Error::Service)?;
        // SAFETY: the buffer is valid for `bytes` bytes.
        let used = unsafe { libc::proc_listpids(OWN, uid, pids.as_mut_ptr().cast(), bytes) };
        // At least this process is there.
        let used = usize::try_from(used).map_err(|_| Error::Service)? / size;
        if used == 0 {
            return Err(Error::Service);
        }
        // A full buffer may hide the rest.
        if used < room {
            pids.truncate(used);
            return Ok(pids);
        }
        room *= 2;
    }
}

/// `None` if the process has ended or is no longer one of `uid`.
fn info(uid: u32, pid: i32) -> Result<Option<libc::proc_bsdinfo>> {
    // SAFETY: plain numbers and arrays, for which zero is valid.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = size_of_val(&info) as i32;
    // SAFETY: the buffer is valid for `size` bytes.
    let used =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    if used == size {
        return Ok(Some(info));
    }
    match io::Error::last_os_error().raw_os_error() {
        Some(libc::ESRCH) => Ok(None),
        // Since the list it has started a program that runs as another user,
        // such as `ps` or `sudo`. One that is still listed is never left out.
        Some(libc::EPERM) if !pids(uid)?.contains(&pid) => Ok(None),
        _ => Err(Error::Service),
    }
}

fn path(pid: i32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut bytes = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is valid for its whole length.
    let used = unsafe { libc::proc_pidpath(pid, bytes.as_mut_ptr().cast(), bytes.len() as u32) };
    bytes.truncate(usize::try_from(used).ok().filter(|used| *used > 0)?);
    Some(std::ffi::OsString::from_vec(bytes).into())
}

fn text(name: &[libc::c_char]) -> Vec<u8> {
    let bytes = name.iter().map(|c| *c as u8);
    bytes.take_while(|b| *b != 0).collect()
}

#[cfg(test)]
#[path = "../tests/host.rs"]
mod tests;
