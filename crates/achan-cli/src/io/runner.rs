//! One page per invocation. No workspace paths, accounts or page tokens on the
//! command line, and no login fallback. The default replays a recording. Only
//! an explicit flag selects the executable bound in the marked copy.
#[path = "bound.rs"]
mod bound;
pub(crate) use bound::launch;

use achan_core::io::{
    Effect, Provider,
    read::{Error, ReadPlan, Result, Runner},
};
use serde_json::Value;
use std::{
    env,
    io::{self, IsTerminal, Read, Write},
    process::{Command, ExitCode, Stdio},
    thread,
    time::{Duration, Instant},
};

const MODE: &str = "--achan-replay-v1";
const HEADER: &[u8] = b"achan-replay/v1\n";
const PAGE: usize = 1024 * 1024;
const STDERR: usize = 8192;
const TIMEOUT: Duration = Duration::from_secs(2);
const DENIED: u8 = 20;
const EXPIRED: u8 = 21;
const INVALID: u8 = 22;

fn named_read(provider: &str, operation: &str) -> bool {
    Provider::parse(provider)
        .filter(|p| *p != Provider::Kakao)
        .and_then(|p| p.resolve(operation))
        .is_some_and(|op| matches!(op.effect, Effect::Read | Effect::Import))
}

fn bounded(pipe: impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Runner)?;
    if bytes.len() > limit {
        return Err(Error::OutputLimit);
    }
    Ok(bytes)
}

pub(crate) struct Fake;

impl Runner for Fake {
    fn run(&self, plan: &ReadPlan) -> Result<Vec<u8>> {
        if !named_read(plan.provider(), plan.operation()) {
            return Err(Error::Invalid);
        }
        let input = plan.input();
        if input.len() > PAGE {
            return Err(Error::OutputLimit);
        }
        let exe = env::current_exe().map_err(|_| Error::Runner)?;
        let root = exe.ancestors().last().ok_or(Error::Runner)?;
        let start = Instant::now();
        let mut child = Command::new(&exe)
            .args([MODE, plan.provider(), plan.operation()])
            .env_clear()
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| Error::Runner)?;

        // Drain both streams while writing. On any startup or timeout failure
        // close the child end of every pipe before the scope joins its threads.
        thread::scope(|scope| {
            let result = (|| {
                let mut stdin = child.stdin.take().ok_or(Error::Runner)?;
                let stdout = child.stdout.take().ok_or(Error::Runner)?;
                let stderr = child.stderr.take().ok_or(Error::Runner)?;
                let writer = thread::Builder::new()
                    .spawn_scoped(scope, move || {
                        stdin.write_all(HEADER)?;
                        stdin.write_all(input)
                    })
                    .map_err(|_| Error::Runner)?;
                let output = thread::Builder::new()
                    .spawn_scoped(scope, move || bounded(stdout, PAGE))
                    .map_err(|_| Error::Runner)?;
                let errors = thread::Builder::new()
                    .spawn_scoped(scope, move || bounded(stderr, STDERR))
                    .map_err(|_| Error::Runner)?;
                let status = loop {
                    if start.elapsed() >= TIMEOUT {
                        return Err(Error::Timeout);
                    }
                    if let Some(status) = child.try_wait().map_err(|_| Error::Runner)? {
                        break status;
                    }
                    thread::sleep(Duration::from_millis(5));
                };
                let bytes = output.join().map_err(|_| Error::Runner)??;
                let diagnostics = errors.join().map_err(|_| Error::Runner)??;
                writer
                    .join()
                    .map_err(|_| Error::Runner)?
                    .map_err(|_| Error::Runner)?;
                match status.code().and_then(|n| u8::try_from(n).ok()) {
                    Some(0) if diagnostics.is_empty() && bytes == input => Ok(bytes),
                    Some(DENIED) => Err(Error::ResourceDenied),
                    Some(EXPIRED) => Err(Error::SessionExpired),
                    Some(INVALID) => Err(Error::Invalid),
                    _ => Err(Error::Runner),
                }
            })();
            if result.is_err() {
                let _ = child.kill();
                let _ = child.wait();
            }
            result
        })
    }
}

pub(crate) enum Transport {
    Recorded,
    Bound(bound::Bound),
}

impl Transport {
    pub(crate) fn select(root: &std::path::Path, bound: bool) -> Self {
        if bound {
            Self::Bound(bound::Bound::new(root))
        } else {
            Self::Recorded
        }
    }
}

impl Runner for Transport {
    fn recorded(&self) -> bool {
        matches!(self, Self::Recorded)
    }
    fn ready(&self, plan: &ReadPlan) -> Result<()> {
        match self {
            Self::Recorded => Ok(()),
            Self::Bound(b) => b.ready(plan),
        }
    }
    fn run(&self, plan: &ReadPlan) -> Result<Vec<u8>> {
        match self {
            Self::Recorded => Fake.run(plan),
            Self::Bound(b) => b.run(plan),
        }
    }
}

pub(crate) fn helper() -> Option<ExitCode> {
    let mut args = env::args_os().skip(1);
    if args.next()? != MODE {
        return None;
    }
    Some(ExitCode::from(replay(args).unwrap_or(INVALID)))
}

// A direct invocation has no file or network operations. Only a framed page
// on stdin can supply data, and interactive streams are refused.
fn replay(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<u8> {
    let provider = args.next()?.into_string().ok()?;
    let operation = args.next()?.into_string().ok()?;
    if args.next().is_some()
        || !named_read(&provider, &operation)
        || io::stdin().is_terminal()
        || io::stdout().is_terminal()
        || io::stderr().is_terminal()
    {
        return None;
    }
    let mut stdin = io::stdin().lock();
    let mut header = [0; HEADER.len()];
    stdin.read_exact(&mut header).ok()?;
    if header.as_slice() != HEADER {
        return None;
    }
    let bytes = bounded(stdin, PAGE).ok()?;
    let page = serde_json::from_slice::<Value>(&bytes).ok()?;
    let error = page.as_object()?.get("fake_error");
    match error {
        None => {
            io::stdout().lock().write_all(&bytes).ok()?;
            Some(0)
        }
        Some(code) => match code.as_str()? {
            "resource_denied" => Some(DENIED),
            "session_expired" => Some(EXPIRED),
            "timeout" => {
                thread::sleep(TIMEOUT * 2);
                Some(1)
            }
            "output_limit" => {
                io::stdout().lock().write_all(&vec![b'x'; PAGE + 1]).ok()?;
                Some(1)
            }
            "runner" => {
                io::stderr()
                    .lock()
                    .write_all(b"SYNTHETIC_SECRET SYNTHETIC_BODY")
                    .ok()?;
                Some(1)
            }
            _ => None,
        },
    }
}
