#![windows_subsystem = "windows"]
fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--index-helper") {
        if let Some(p) = args.get(1) {
            swiftexplorer::mft::helper::serve(p);
        }
        return;
    }
    if args.first().is_some_and(|a| a == "--files") {
        swiftexplorer::engine::expose_placeholders();
        std::process::exit(!swiftexplorer::files::run_alone(&args[1..]) as i32);
    }
    // Started with administrator rights, only to name a drive.
    if let [a, root, name] = &args[..]
        && a == "--label"
    {
        let r = swiftexplorer::info::set_label(&format!("{root}\\"), name.trim_matches(' '));
        std::process::exit(r.map_or_else(|e| e.code().0, |_| 0));
    }
    if args.first().is_some_and(|a| a == "--helper") {
        return swiftexplorer::helper::run();
    }
    if args.first().is_some_and(|a| a == "--background") {
        swiftexplorer::backdrop::run();
        swiftexplorer::engine::leave();
    }
    // For scripts: the same switch as in the options.
    if args.first().is_some_and(|a| a == "--replace") {
        let r = match args.get(1).map(|s| s.as_str()) {
            Some("on") => swiftexplorer::replace::set(true),
            Some("off") => swiftexplorer::replace::set(false),
            _ => std::process::exit(2),
        };
        std::process::exit(r.is_err() as i32);
    }
    let timing = args.iter().any(|a| a == "--time");
    args.retain(|a| a != "--time");
    let r = if args.first().is_some_and(|a| a == "--props") {
        swiftexplorer::props::run_alone(args.split_off(1), timing)
    } else {
        swiftexplorer::app::run(args, timing)
    };
    if let Err(e) = r {
        eprintln!("{e}");
        std::process::exit(1);
    }
    // Everything of ours is finished here. An ordinary exit would now unload
    // parts of Windows whose threads are gone; its PDF engine then waits for
    // them forever.
    swiftexplorer::engine::leave();
}
