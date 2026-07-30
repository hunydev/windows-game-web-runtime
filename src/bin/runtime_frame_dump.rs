use std::fs;
use std::path::PathBuf;
use windows_game_web_runtime::{
    PeError, Result, TraceInputEvent, TraceOptions, parse_virtual_key_name, trace_entry_file,
};

#[derive(Debug)]
struct Args {
    exe: PathBuf,
    out: PathBuf,
    global_name: String,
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
    let input_summary = input_summary_js(&args.options);
    let outcome = trace_entry_file(&args.exe, args.options)?;
    let frame = outcome
        .display_frame
        .ok_or_else(|| PeError::Format("trace did not produce a display frame".to_string()))?;
    let debug_snapshot = debug_snapshot_js(&outcome.debug_snapshot);
    if let Some(parent) = args.out.parent() {
        fs::create_dir_all(parent)?;
    }
    let dirty = frame
        .dirty
        .map(|rect| {
            format!(
                "{{left:{},top:{},right:{},bottom:{}}}",
                rect.left, rect.top, rect.right, rect.bottom
            )
        })
        .unwrap_or_else(|| "null".to_string());
    let indexed_stats = frame
        .indexed
        .as_ref()
        .map(|indexed| indexed_stats_js(indexed))
        .unwrap_or_else(|| "null".to_string());
    let js = format!(
        "window.{}={{width:{},height:{},frameCounter:{},dirty:{},indexedStats:{},inputSummary:{},debugSnapshot:{},rgbaBase64:\"{}\"}};\n",
        args.global_name,
        frame.width,
        frame.height,
        frame.frame_counter,
        dirty,
        indexed_stats,
        input_summary,
        debug_snapshot,
        encode_base64(&frame.rgba)
    );
    fs::write(&args.out, js)?;
    println!(
        "wrote {} ({}x{}, frame_counter={}, rgba={} bytes, result={:?})",
        args.out.to_string_lossy().replace('\\', "/"),
        frame.width,
        frame.height,
        frame.frame_counter,
        frame.rgba.len(),
        outcome.result
    );
    Ok(())
}

fn parse_args() -> Result<Args> {
    let mut exe = None;
    let mut out = PathBuf::from("web/frame.js");
    let mut global_name = "RUNTIME_FRAME".to_string();
    let mut options = TraceOptions {
        max_steps: 250_000,
        continue_after_imports: true,
        ..TraceOptions::default()
    };
    let mut tap_keys = Vec::new();
    let mut tap_step = 62_000usize;
    let mut tap_duration_steps = 20_000usize;
    let mut iter = std::env::args().skip(1);

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--exe" => exe = Some(next_path(&mut iter, "--exe")?),
            "--out" => out = next_path(&mut iter, "--out")?,
            "--global-name" => {
                global_name = next_value(&mut iter, "--global-name")?;
                validate_global_name(&global_name)?;
            }
            "--max-steps" => {
                let value = next_value(&mut iter, "--max-steps")?;
                options.max_steps = value.parse::<usize>().map_err(|err| {
                    PeError::Format(format!("invalid --max-steps value {value}: {err}"))
                })?;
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
            "--help" | "-h" => {
                print_help();
                std::process::exit(0);
            }
            other => return Err(PeError::Format(format!("unknown argument: {other}"))),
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
        exe: exe.ok_or_else(|| PeError::Format("--exe is required".to_string()))?,
        out,
        global_name,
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

fn print_help() {
    println!(
        "Usage: runtime-frame-dump --exe ./local-program.exe [--out ./local-frame.js] [--global-name RUNTIME_FRAME] [--max-steps 250000] [--hold-key Enter] [--tap-key Enter --tap-step 62000 --tap-duration-steps 20000]"
    );
}

fn validate_global_name(value: &str) -> Result<()> {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return Err(PeError::Format("--global-name cannot be empty".to_string()));
    };
    if !(first == '_' || first == '$' || first.is_ascii_alphabetic()) {
        return Err(PeError::Format(format!(
            "invalid --global-name {value:?}: first character must be ASCII letter, _, or $"
        )));
    }
    if chars.any(|ch| !(ch == '_' || ch == '$' || ch.is_ascii_alphanumeric())) {
        return Err(PeError::Format(format!(
            "invalid --global-name {value:?}: only ASCII letters, digits, _, and $ are supported"
        )));
    }
    Ok(())
}

fn input_summary_js(options: &TraceOptions) -> String {
    let held = options
        .held_keys
        .iter()
        .map(|key| format!("{:?}", key.label()))
        .collect::<Vec<_>>()
        .join(",");
    let events = options
        .input_events
        .iter()
        .map(|event| {
            format!(
                "{{step:{},key:{:?},down:{}}}",
                event.step,
                event.key.label(),
                event.down
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!("{{heldKeys:[{held}],events:[{events}]}}")
}

fn indexed_stats_js(indexed: &[u8]) -> String {
    let mut counts = [0usize; 256];
    for &value in indexed {
        counts[value as usize] += 1;
    }
    let unique = counts.iter().filter(|&&count| count != 0).count();
    let mut top = counts
        .iter()
        .enumerate()
        .filter(|&(_, &count)| count != 0)
        .map(|(index, &count)| (index, count))
        .collect::<Vec<_>>();
    top.sort_by_key(|entry| std::cmp::Reverse(entry.1));
    top.truncate(12);
    let top = top
        .into_iter()
        .map(|(index, count)| format!("[{index},{count}]"))
        .collect::<Vec<_>>()
        .join(",");
    format!("{{unique:{unique},top:[{top}]}}")
}

fn debug_snapshot_js(snapshot: &windows_game_web_runtime::DebugSnapshot) -> String {
    format!(
        "{{renderEnabled:{},logoAnimEnabled:{},pendingPaletteRefresh:{},inputHeldBits:{},inputPressedBits:{},internalReturn:{},internalEscape:{},internalSpace:{},internalLeft:{},internalRight:{},internalUp:{},internalDown:{},lastLookupTable:{},lastLookupFound:{},lastLookupTarget:{:?},lastLookupProbe:{:?}}}",
        snapshot.render_enabled,
        snapshot.logo_anim_enabled,
        snapshot.pending_palette_refresh,
        snapshot.input_held_bits,
        snapshot.input_pressed_bits,
        snapshot.internal_return,
        snapshot.internal_escape,
        snapshot.internal_space,
        snapshot.internal_left,
        snapshot.internal_right,
        snapshot.internal_up,
        snapshot.internal_down,
        snapshot.last_lookup_table,
        snapshot.last_lookup_found,
        snapshot.last_lookup_target,
        snapshot.last_lookup_probe
    )
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut index = 0usize;
    while index < bytes.len() {
        let b0 = bytes[index];
        let b1 = bytes.get(index + 1).copied().unwrap_or(0);
        let b2 = bytes.get(index + 2).copied().unwrap_or(0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if index + 1 < bytes.len() {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if index + 2 < bytes.len() {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        index += 3;
    }
    out
}
