use std::env;
use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use writing_reconstruction::analyze::{AnalyzeConfig, analyze_reader};

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("analyze") => analyze_command(args.collect()),
        Some("record") => record_command(args.collect()),
        Some("help" | "--help" | "-h") | None => {
            print_help();
            Ok(())
        }
        Some("replay") => bail!(
            "the replay command was replaced by `analyze --events EVENTS --document DOCUMENT`"
        ),
        Some(command) => bail!("unknown command {command:?}; run with --help"),
    }
}

fn analyze_command(args: Vec<String>) -> Result<()> {
    let mut events = None;
    let mut document = None;
    let mut app = None;
    let mut output = None;
    let mut min_words = 2_usize;
    let mut compact = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--events" | "-e" => {
                index += 1;
                events = Some(PathBuf::from(
                    args.get(index).context("--events requires a path")?,
                ));
            }
            "--document" | "-d" => {
                index += 1;
                document = Some(PathBuf::from(
                    args.get(index).context("--document requires a path")?,
                ));
            }
            "--app" => {
                index += 1;
                app = Some(
                    args.get(index)
                        .context("--app requires a bundle ID")?
                        .clone(),
                );
            }
            "--output" | "-o" => {
                index += 1;
                output = Some(PathBuf::from(
                    args.get(index).context("--output requires a path")?,
                ));
            }
            "--min-words" => {
                index += 1;
                min_words = args
                    .get(index)
                    .context("--min-words requires an integer")?
                    .parse()
                    .context("--min-words must be an integer")?;
                if min_words == 0 {
                    bail!("--min-words must be at least 1");
                }
            }
            "--compact" => compact = true,
            value => bail!("unknown analyze option {value:?}"),
        }
        index += 1;
    }

    let events = events.context("analyze requires --events EVENTS.jsonl")?;
    let document = document.context("analyze requires --document DOCUMENT.txt")?;
    let events_file = File::open(&events)
        .with_context(|| format!("failed to open events file {}", events.display()))?;
    let document_text = std::fs::read_to_string(&document).with_context(|| {
        format!(
            "failed to read {} as a UTF-8 text document",
            document.display()
        )
    })?;
    let report = analyze_reader(
        BufReader::new(events_file),
        &document_text,
        AnalyzeConfig { app, min_words },
    )?;

    let mut writer: Box<dyn Write> = match output {
        Some(path) => {
            Box::new(BufWriter::new(File::create(&path).with_context(|| {
                format!("failed to create {}", path.display())
            })?))
        }
        None => Box::new(BufWriter::new(std::io::stdout().lock())),
    };
    if compact {
        serde_json::to_writer(&mut writer, &report)?;
    } else {
        serde_json::to_writer_pretty(&mut writer, &report)?;
    }
    writer.write_all(b"\n")?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn record_command(args: Vec<String>) -> Result<()> {
    use writing_reconstruction::recorder::{RecorderConfig, record};

    let mut output = PathBuf::from("keys.jsonl");
    let mut duration = None;
    let mut request_permissions = true;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--output" | "-o" => {
                index += 1;
                output = PathBuf::from(args.get(index).context("--output requires a path")?);
            }
            "--duration" => {
                index += 1;
                let seconds: f64 = args
                    .get(index)
                    .context("--duration requires seconds")?
                    .parse()
                    .context("--duration must be a number")?;
                if !seconds.is_finite() || seconds <= 0.0 {
                    bail!("--duration must be greater than zero");
                }
                duration = Some(Duration::from_secs_f64(seconds));
            }
            "--no-permission-prompt" => request_permissions = false,
            value => bail!("unknown record option {value:?}"),
        }
        index += 1;
    }
    record(RecorderConfig {
        output,
        duration,
        request_permissions,
    })
}

#[cfg(not(target_os = "macos"))]
fn record_command(_args: Vec<String>) -> Result<()> {
    bail!("the recorder is only available on macOS")
}

fn print_help() {
    println!(
        "writing-reconstruction\n\n\
         Usage:\n  \
           writing-reconstruction record [-o KEYS.jsonl] [--duration SECONDS]\n  \
           writing-reconstruction analyze --events KEYS.jsonl --document DOCUMENT.txt [options]\n\n\
         Analyze options:\n  \
           --app BUNDLE_ID     Restrict evidence to keys recorded in one focused app\n  \
           --min-words N       Minimum exact word run accepted as evidence (default: 2)\n  \
           -o, --output FILE   Write the JSON construction report to a file\n  \
           --compact           Emit compact JSON\n\n\
         The analyzer reports which final-document spans were observed as typed.\n  \
         Unobserved spans are evidence gaps, not definitive proof of copy/paste."
    );
}
