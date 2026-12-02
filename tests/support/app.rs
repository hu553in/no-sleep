use std::{env, panic::catch_unwind, path::PathBuf, process};

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2_app_kit::NSApplicationDidFinishLaunchingNotification;
use objc2_foundation::{NSNotificationCenter, ns_string};

mod menu;

#[path = "mod.rs"]
mod support;

fn main() -> Result<(), String> {
    let mut args = env::args_os().skip(1);
    let directory = PathBuf::from(args.next().ok_or("missing test preferences directory")?);
    let prefs = support::preferences(&directory);
    prefs.setInteger_forKey(0, ns_string!("mcpPort"));
    let alarm = args
        .next()
        .is_some_and(|arg| arg == "--check-menu")
        .then(|| menu::seed_alarm(&prefs));
    let ready = RcBlock::new(move |_| {
        // AppKit can notify this observer before the app delegate finishes the same notification.
        let directory = directory.clone();
        DispatchQueue::main().exec_async(move || {
            if let Some(id) = alarm {
                let result =
                    catch_unwind(|| menu::check_actions(&support::preferences(&directory), id));
                if result.is_ok() {
                    println!("Menu checks passed");
                }
                process::exit(i32::from(result.is_err()));
            }
            // Only a successful bind writes the assigned port to these private preferences.
            let prefs = support::preferences(&directory);
            println!("{}", prefs.integerForKey(ns_string!("mcpPort")));
        });
    });
    let _observer = unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidFinishLaunchingNotification),
            None,
            None,
            &ready,
        )
    };
    no_sleep::run(prefs, 0)
}
