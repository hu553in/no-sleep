use objc2_foundation::NSUserDefaults;

fn main() -> Result<(), String> {
    no_sleep::run(NSUserDefaults::standardUserDefaults(), 7521)
}
