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
