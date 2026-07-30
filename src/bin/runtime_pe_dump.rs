use std::path::PathBuf;
use windows_game_web_runtime::{PeError, Result, parse_pe_file, write_milestone_outputs};

#[derive(Debug)]
struct Args {
    exe: PathBuf,
    assets: Vec<PathBuf>,
    out: PathBuf,
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args = parse_args()?;
    let report = parse_pe_file(&args.exe)?;
    let manifest = write_milestone_outputs(&report, &args.assets, &args.out)?;
    println!("wrote {}", manifest.pe_layout_json);
    println!("wrote {}", manifest.imports_json);
    println!("wrote {}", manifest.baseline_md);
    println!("wrote {}", manifest.m2_instruction_candidates_md);
    Ok(())
}

fn parse_args() -> Result<Args> {
    let mut exe = None;
    let mut assets = Vec::new();
    let mut out = PathBuf::from("docs");
    let mut iter = std::env::args().skip(1);

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--exe" => {
                exe = Some(next_path(&mut iter, "--exe")?);
            }
            "--asset" => {
                assets.push(next_path(&mut iter, "--asset")?);
            }
            "--asset-dir" => {
                assets.push(next_path(&mut iter, "--asset-dir")?);
            }
            "--out" => {
                out = next_path(&mut iter, "--out")?;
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

    Ok(Args {
        exe: exe.ok_or_else(|| PeError::Format("--exe is required".into()))?,
        assets,
        out,
    })
}

fn next_path(iter: &mut impl Iterator<Item = String>, name: &str) -> Result<PathBuf> {
    iter.next()
        .map(PathBuf::from)
        .ok_or_else(|| PeError::Format(format!("{name} requires a path value")))
}

fn print_help() {
    println!(
        "Usage: runtime-pe-dump --exe ./local-program.exe --asset ./local-data.fld --asset ./local-music.mlk --asset ./local-audio.wlk --asset-dir ./local-saves --out ./local-report"
    );
}
