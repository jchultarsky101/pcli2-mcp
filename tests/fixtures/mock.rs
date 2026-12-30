use std::{env, fs, process};

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    if env::var("PCLI2_TEST_FAIL").as_deref() == Ok("1") {
        eprintln!(r#"{{"code":67,"kind":"fail","level":"ERROR","message":"forced test failure"}}"#);
        process::exit(67);
    }
    match args.first().map(String::as_str) {
        Some("--version") => return println!("pcli2 9.9.9"),
        Some("oops") => {
            eprintln!(
                r#"{{"code":67,"kind":"not_found","level":"ERROR","message":"mock failure"}}"#
            );
            println!("partial stdout");
            process::exit(67);
        }
        Some("sleep-test") => {
            fs::write(&args[1], process::id().to_string()).unwrap();
            std::thread::sleep(std::time::Duration::from_secs(10));
        }
        _ => {}
    }
    if env::var("PCLI2_TEST_WARN").as_deref() == Ok("1") {
        eprintln!(r#"{{"level":"WARN","message":"further matches were not fetched"}}"#);
        return println!("[]");
    }
    if args.starts_with(&["asset".into(), "thumbnail".into()]) {
        let output = args.windows(2).find(|a| a[0] == "--output").unwrap();
        return fs::write(&output[1], b"\x89PNG\r\n\x1a\nmock").unwrap();
    }
    if args.starts_with(&["auth".into(), "login".into()]) {
        assert_eq!(env::var("PCLI2_CLIENT_SECRET").unwrap(), "test-only-secret");
    }
    for arg in args {
        println!("{arg}");
    }
    print!("ENV");
    for key in [
        "NO_INPUT",
        "NO_COLOR",
        "NO_UPDATE_CHECK",
        "ERROR_FORMAT",
        "FORMAT",
        "SAFE_CSV",
    ] {
        print!(
            " {key}={}",
            env::var(format!("PCLI2_{key}")).unwrap_or_default()
        );
    }
    println!();
}
