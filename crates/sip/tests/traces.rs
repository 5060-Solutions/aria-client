//! Golden traces: each `tests/fixtures/<pbx>/*.sip` script is played into the stack on
//! a virtual clock, and everything it sends and reports is compared with the `.out`
//! file next to it. `BLESS=1 cargo test -p aria-sip --test traces` rewrites the
//! goldens; review the diff. The script format is in `tests/FIXTURES.md`.

use std::path::{Path, PathBuf};

fn scripts() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut out = Vec::new();
    for sub in [
        "aria",
        "asterisk",
        "asterisk-captured",
        "freeswitch",
        "aria-flow",
    ] {
        let Ok(rd) = std::fs::read_dir(root.join(sub)) else {
            continue;
        };
        for e in rd.flatten() {
            if e.path().extension().is_some_and(|x| x == "sip") {
                out.push(e.path());
            }
        }
    }
    out.sort();
    out
}

#[test]
fn every_pbx_has_fixtures() {
    let all = scripts();
    for sub in [
        "aria",
        "asterisk",
        "asterisk-captured",
        "freeswitch",
        "aria-flow",
    ] {
        assert!(
            all.iter()
                .any(|p| p.parent().is_some_and(|d| d.ends_with(sub))),
            "no fixtures for {sub}"
        );
    }
}

#[test]
fn golden_traces() {
    let bless = std::env::var_os("BLESS").is_some();
    let mut failures = Vec::new();
    for script in scripts() {
        let text = std::fs::read_to_string(&script).expect("script");
        let transcript = match aria_sip::testing::trace::run(&text) {
            Ok(t) => t.text,
            Err(e) => {
                failures.push(format!("{}: {e}", script.display()));
                continue;
            }
        };
        let golden = script.with_extension("out");
        if bless {
            std::fs::write(&golden, &transcript).expect("write golden");
            continue;
        }
        let expected = std::fs::read_to_string(&golden).unwrap_or_default();
        if expected != transcript {
            failures.push(format!(
                "{} differs from {}:\n{}",
                script.display(),
                golden.display(),
                first_difference(&expected, &transcript)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

fn first_difference(expected: &str, got: &str) -> String {
    for (i, (a, b)) in expected.lines().zip(got.lines()).enumerate() {
        if a != b {
            return format!("line {}:\n  expected: {a}\n  got:      {b}", i + 1);
        }
    }
    format!(
        "lengths differ: expected {} lines, got {}",
        expected.lines().count(),
        got.lines().count()
    )
}
