use std::{env, path::Path};

#[path = "mod.rs"]
mod support;

fn main() -> Result<(), String> {
    let directory = env::args_os()
        .nth(1)
        .ok_or("missing test preferences directory")?;
    no_sleep::run(support::preferences(Path::new(&directory)))
}
