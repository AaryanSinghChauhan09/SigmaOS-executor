//! SigmaOS-executor — sandboxed command execution.
//!
//! Runs external commands with a scrubbed environment, optional
//! timeout, working-directory control, and captured output.
//! No unsafe code; relies on std::process with pre_exec-free design.

use std::collections::BTreeMap;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Execution request.
#[derive(Debug, Clone)]
pub struct ExecRequest {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>, // extra env on top of scrubbed base
    pub timeout: Option<Duration>,
    pub scrub_env: bool, // if true, start from empty env
}

impl Default for ExecRequest {
    fn default() -> Self {
        Self {
            program: String::new(),
            args: vec![],
            cwd: None,
            env: BTreeMap::new(),
            timeout: Some(Duration::from_secs(30)),
            scrub_env: true,
        }
    }
}

/// Execution outcome.
#[derive(Debug)]
pub struct ExecResult {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub elapsed: Duration,
    pub timed_out: bool,
}

/// Minimal safe environment for scrubbed execution.
const SAFE_ENV: &[&str] = &[
    "PATH", "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "TERM", "TMPDIR",
];

/// Build the scrubbed base environment.
pub fn base_env() -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for k in SAFE_ENV {
        if let Ok(v) = std::env::var(k) {
            env.insert(k.to_string(), v);
        }
    }
    // PATH fallback if missing
    if !env.contains_key("PATH") {
        env.insert("PATH".into(), "/usr/local/bin:/usr/bin:/bin".into());
    }
    env
}

/// Validate a request before execution.
pub fn validate(req: &ExecRequest) -> Result<(), String> {
    if req.program.is_empty() {
        return Err("empty program".into());
    }
    if req.program.contains('\0') || req.args.iter().any(|a| a.contains('\0')) {
        return Err("NUL byte in program/args".into());
    }
    if let Some(cwd) = &req.cwd {
        if !std::path::Path::new(cwd).is_dir() {
            return Err(format!("cwd not a directory: {cwd}"));
        }
    }
    // block obviously dangerous interpreters with -c unless allowed? Keep permissive:
    // executor's job is isolation of env/cwd/time, not seccomp.
    Ok(())
}

/// Execute a request. Captures stdout+stderr (bounded), enforces timeout.
pub fn execute(req: &ExecRequest) -> Result<ExecResult, String> {
    validate(req)?;
    let start = Instant::now();

    let mut cmd = Command::new(&req.program);
    cmd.args(&req.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if req.scrub_env {
        cmd.env_clear();
        for (k, v) in base_env() {
            cmd.env(k, v);
        }
    }
    for (k, v) in &req.env {
        cmd.env(k, v);
    }
    if let Some(cwd) = &req.cwd {
        cmd.current_dir(cwd);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("spawn {}: {e}", req.program))?;

    // Read pipes on threads to avoid deadlock on large output.
    let out_pipe = child.stdout.take().ok_or("no stdout pipe")?;
    let err_pipe = child.stderr.take().ok_or("no stderr pipe")?;
    let h_out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out_pipe.take(64 * 1024).read_to_end(&mut buf);
        buf
    });
    let h_err = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = err_pipe.take(64 * 1024).read_to_end(&mut buf);
        buf
    });

    // Wait with timeout via polling.
    let timeout = req.timeout.unwrap_or(Duration::from_secs(30));
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    timed_out = true;
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(format!("wait: {e}")),
        }
    };

    let stdout = String::from_utf8_lossy(&h_out.join().unwrap_or_default()).to_string();
    let stderr = String::from_utf8_lossy(&h_err.join().unwrap_or_default()).to_string();

    Ok(ExecResult {
        success: status.as_ref().map(|s| s.success()).unwrap_or(false),
        code: status.and_then(|s| s.code()),
        stdout,
        stderr,
        elapsed: start.elapsed(),
        timed_out,
    })
}

/// Convenience: run with args slice.
pub fn run(program: &str, args: &[&str]) -> Result<ExecResult, String> {
    let req = ExecRequest {
        program: program.to_string(),
        args: args.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    };
    execute(&req)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_echo() {
        let r = run("/bin/echo", &["hello"]).unwrap();
        assert!(r.success);
        assert_eq!(r.stdout.trim(), "hello");
    }

    #[test]
    fn env_scrubbed() {
        let req = ExecRequest {
            program: "/usr/bin/env".into(),
            args: vec![],
            scrub_env: true,
            ..Default::default()
        };
        let r = execute(&req).unwrap();
        assert!(!r.stdout.contains("AWS_SECRET"));
        assert!(r.stdout.contains("PATH="));
    }

    #[test]
    fn env_extra_added() {
        let mut env = BTreeMap::new();
        env.insert("SIGMAOS_TEST_VAR".into(), "present".into());
        let req = ExecRequest {
            program: "/usr/bin/env".into(),
            args: vec![],
            env,
            scrub_env: true,
            ..Default::default()
        };
        let r = execute(&req).unwrap();
        assert!(r.stdout.contains("SIGMAOS_TEST_VAR=present"));
    }

    #[test]
    fn timeout_kills() {
        let req = ExecRequest {
            program: "/bin/sleep".into(),
            args: vec!["5".into()],
            timeout: Some(Duration::from_millis(200)),
            ..Default::default()
        };
        let r = execute(&req).unwrap();
        assert!(r.timed_out);
        assert!(r.elapsed < Duration::from_secs(3));
    }

    #[test]
    fn spawn_error() {
        let req = ExecRequest {
            program: "/nonexistent-binary-xyz".into(),
            ..Default::default()
        };
        assert!(execute(&req).is_err());
    }

    #[test]
    fn bad_cwd_rejected() {
        let req = ExecRequest {
            program: "/bin/true".into(),
            cwd: Some("/nonexistent-dir".into()),
            ..Default::default()
        };
        assert!(execute(&req).is_err());
    }
}
