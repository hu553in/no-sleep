use std::path::Path;

use objc2::{AnyThread, rc::Retained};
use objc2_foundation::{NSString, NSUserDefaults};

pub fn preferences(directory: &Path) -> Retained<NSUserDefaults> {
    let path = directory.join("preferences");
    let suite = NSString::from_str(path.to_str().unwrap());
    NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&suite)).unwrap()
}
