use std::env;
use std::time::Duration;

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 3 {
        println!(
            "usage: {} <program> [args...] [--timeout SECS] [--env K=V]... [--no-scrub]",
            args[0]
        );
        return;
    }
    let program = args[1].clone();
    let mut rest = Vec::new();
    let mut timeout = Some(Duration::from_secs(30));
    let mut extra_env = std::collections::BTreeMap::new();
    let mut scrub = true;
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--timeout" => {
                timeout = args
                    .get(i + 1)
                    .and_then(|s| s.parse().ok())
                    .map(Duration::from_secs);
                i += 2;
            }
            "--env" => {
                if let Some(kv) = args.get(i + 1).and_then(|s| s.split_once('=')) {
                    extra_env.insert(kv.0.to_string(), kv.1.to_string());
                }
                i += 2;
            }
            "--no-scrub" => {
                scrub = false;
                i += 1;
            }
            s => {
                rest.push(s.to_string());
                i += 1;
            }
        }
    }
    let req = executor::ExecRequest {
        program,
        args: rest,
        env: extra_env,
        timeout,
        scrub_env: scrub,
        ..Default::default()
    };
    match executor::execute(&req) {
        Ok(r) => {
            print!("{}", r.stdout);
            eprint!("{}", r.stderr);
            if r.timed_out {
                eprintln!("[timed out after {:?}]", r.elapsed);
            }
            std::process::exit(r.code.unwrap_or(if r.timed_out { 124 } else { 1 }));
        }
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(127);
        }
    }
}
