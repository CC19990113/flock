//! Native Windows fixture for room_coord_adapter_repro. The test controls
//! the response format and exit barrier through files next to the executable.
use std::io::{self, Write};
use std::{env, fs, thread, time::Duration};

fn main() {
    let exe = env::current_exe().unwrap();
    let root = exe.parent().unwrap();
    let args = env::args().skip(1).collect::<Vec<_>>();
    if args.first().is_some_and(|arg| arg == "--help") {
        println!("Usage: --cli -p --print --output-format");
        return;
    }
    fs::write(
        root.join("cwd"),
        env::current_dir().unwrap().to_string_lossy().as_bytes(),
    )
    .unwrap();
    let mut prompt = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("prompt"))
        .unwrap();
    for arg in args {
        if arg.contains("review the draft") {
            writeln!(prompt, "{arg}").unwrap();
        }
    }
    if root.join("hold").exists() {
        let init = fs::read_to_string(root.join("init")).unwrap();
        println!("{init}\n{init}");
        io::stdout().flush().unwrap();
        while root.join("hold").exists() {
            thread::sleep(Duration::from_millis(10));
        }
    }
    if root.join("fail").exists() {
        eprintln!("controlled adapter failure");
        std::process::exit(7);
    }
    println!("{}", fs::read_to_string(root.join("result")).unwrap());
}
