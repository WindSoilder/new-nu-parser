//! A reproducible latency probe, not a pass/fail performance test.
use new_nu_parser::completions::{
    CompletionRequest, CompletionSession, analyze, complete, complete_analysis,
};
use nu_protocol::{Signature, SyntaxShape, Type};
use std::{
    hint::black_box,
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn measure(mut operation: impl FnMut(), iterations: usize) -> (Duration, Duration) {
    for _ in 0..10 {
        operation();
    }
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = Instant::now();
        operation();
        samples.push(start.elapsed());
    }
    samples.sort_unstable();
    (
        samples[iterations / 2],
        samples[(iterations - 1) * 95 / 100],
    )
}

fn print_measurement(label: &str, measurements: (Duration, Duration)) {
    println!(
        "{label:26} median={:9.2} us  p95={:9.2} us",
        measurements.0.as_secs_f64() * 1_000_000.0,
        measurements.1.as_secs_f64() * 1_000_000.0,
    );
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let iterations = std::env::args()
        .nth(1)
        .map(|value| value.parse::<usize>())
        .transpose()?
        .unwrap_or(200);
    if iterations == 0 {
        return Err("iteration count must be greater than zero".into());
    }
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let fixture = Fixture(std::env::temp_dir().join(format!(
        "new-nu-completion-bench-{}-{nonce}",
        std::process::id(),
    )));
    std::fs::create_dir_all(fixture.0.join("bin"))?;
    std::fs::create_dir(fixture.0.join("folder"))?;
    for index in 0..200 {
        std::fs::write(fixture.0.join(format!("file-{index:03}.txt")), "")?;
    }
    for index in 0..20 {
        let path = fixture.0.join("bin").join(format!("tool-{index:02}"));
        std::fs::write(&path, "")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        }
    }
    let mut session = CompletionSession::new(&fixture.0);
    session.set_path(vec![fixture.0.join("bin")]);
    session.insert_command(Signature::new("open").required("path", SyntaxShape::Filepath, "path"));
    session.insert_command(Signature::new("str join").optional(
        "separator",
        SyntaxShape::String,
        "separator",
    ));
    for index in 0..1_000 {
        session.insert_command(Signature::new(format!("command-{index:04}")).optional(
            "path",
            SyntaxShape::Filepath,
            "path",
        ));
        session.insert_variable(format!("variable_{index:04}"), Type::Int, None);
    }
    println!(
        "profile={}, samples={iterations}, session=1000 commands + 1000 variables, fixture=200 files + 20 PATH entries",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
    );
    for (name, line) in [
        (
            "nested/incomplete",
            "do { |row| print ($\"nested($variable_00",
        ),
        ("command prefix", "command-09"),
        ("file argument", "open file-1"),
    ] {
        let analysis = analyze(line, line.len());
        print_measurement(
            &format!("{name}: analysis"),
            measure(
                || {
                    black_box(analyze(black_box(line), line.len()));
                },
                iterations,
            ),
        );
        print_measurement(
            &format!("{name}: providers"),
            measure(
                || {
                    black_box(complete_analysis(black_box(&analysis), line, &session));
                },
                iterations,
            ),
        );
        print_measurement(
            &format!("{name}: total"),
            measure(
                || {
                    black_box(complete(
                        CompletionRequest {
                            line,
                            cursor: line.len(),
                        },
                        &session,
                    ));
                },
                iterations,
            ),
        );
    }
    Ok(())
}
