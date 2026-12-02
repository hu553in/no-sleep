use std::{env, path::PathBuf};

mod menu;

#[path = "mod.rs"]
mod support;

fn main() -> Result<(), String> {
    let mut args = env::args_os().skip(1);
    let directory = PathBuf::from(args.next().ok_or("missing test preferences directory")?);
    let prefs = support::preferences(&directory);
    if args.next().is_some_and(|arg| arg == "--check-menu") {
        menu::schedule_check(directory, &prefs);
    }
    no_sleep::run(prefs)
}
