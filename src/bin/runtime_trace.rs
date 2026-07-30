use std::path::PathBuf;
use windows_game_web_runtime::{
    PeError, Result, TraceInputEvent, TraceOptions, format_trace_log, parse_virtual_key_name,
    trace_entry_file, write_trace_log,
};

#[derive(Debug)]
struct Args {
    exe: PathBuf,
    out: Option<PathBuf>,
    options: TraceOptions,
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args = parse_args()?;
    let outcome = trace_entry_file(&args.exe, args.options)?;
    if let Some(out) = args.out {
        write_trace_log(&out, &outcome)?;
        println!("wrote {}", out.to_string_lossy().replace('\\', "/"));
    } else {
        print!("{}", format_trace_log(&outcome));
    }
    Ok(())
}

fn parse_args() -> Result<Args> {
    let mut exe = None;
    let mut out = None;
    let mut options = TraceOptions::default();
    let mut tap_keys = Vec::new();
    let mut tap_step = 62_000usize;
    let mut tap_duration_steps = 20_000usize;
    let mut iter = std::env::args().skip(1);

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--exe" => {
                exe = Some(next_path(&mut iter, "--exe")?);
            }
            "--out" => {
                out = Some(next_path(&mut iter, "--out")?);
            }
            "--max-steps" => {
                let value = next_value(&mut iter, "--max-steps")?;
                options.max_steps = value.parse::<usize>().map_err(|err| {
                    PeError::Format(format!("invalid --max-steps value {value}: {err}"))
                })?;
            }
            "--continue-imports" => {
                options.continue_after_imports = true;
            }
            "--break-on-api" => {
                options.break_on_api = Some(next_value(&mut iter, "--break-on-api")?);
            }
            "--hold-key" => {
                let value = next_value(&mut iter, "--hold-key")?;
                options.held_keys.push(parse_virtual_key_name(&value)?);
            }
            "--tap-key" => {
                let value = next_value(&mut iter, "--tap-key")?;
                tap_keys.push(parse_virtual_key_name(&value)?);
            }
            "--tap-step" => {
                let value = next_value(&mut iter, "--tap-step")?;
                tap_step = value.parse::<usize>().map_err(|err| {
                    PeError::Format(format!("invalid --tap-step value {value}: {err}"))
                })?;
            }
            "--tap-duration-steps" => {
                let value = next_value(&mut iter, "--tap-duration-steps")?;
                tap_duration_steps = value.parse::<usize>().map_err(|err| {
                    PeError::Format(format!("invalid --tap-duration-steps value {value}: {err}"))
                })?;
            }
            "--start-va" => {
                let value = next_value(&mut iter, "--start-va")?;
                options.start_va = Some(parse_u32(&value)?);
            }
            "--help" | "-h" => {
                print_help();
                std::process::exit(0);
            }
            other => {
                return Err(PeError::Format(format!("unknown argument: {other}")));
            }
        }
    }

    for key in tap_keys {
        options.input_events.push(TraceInputEvent {
            step: tap_step,
            key,
            down: true,
        });
        options.input_events.push(TraceInputEvent {
            step: tap_step.saturating_add(tap_duration_steps),
            key,
            down: false,
        });
    }

    Ok(Args {
        exe: exe.ok_or_else(|| PeError::Format("--exe is required".into()))?,
        out,
        options,
    })
}

fn next_path(iter: &mut impl Iterator<Item = String>, name: &str) -> Result<PathBuf> {
    iter.next()
        .map(PathBuf::from)
        .ok_or_else(|| PeError::Format(format!("{name} requires a path value")))
}

fn next_value(iter: &mut impl Iterator<Item = String>, name: &str) -> Result<String> {
    iter.next()
        .ok_or_else(|| PeError::Format(format!("{name} requires a value")))
}

fn parse_u32(value: &str) -> Result<u32> {
    let trimmed = value.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u32::from_str_radix(hex, 16)
    } else {
        trimmed.parse::<u32>()
    }
    .map_err(|err| PeError::Format(format!("invalid u32 value {value}: {err}")))
}

fn print_help() {
    println!(
        "Usage: runtime-trace --exe ./local-program.exe [--continue-imports] [--break-on-api DirectDrawCreate] [--max-steps 256] [--start-va 0x00437410] [--hold-key Enter] [--tap-key Enter --tap-step 62000 --tap-duration-steps 20000] [--out ./local-trace.log]"
    );
}
