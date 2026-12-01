#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

#[cfg(feature = "client-window")]
mod client_window;

fn main() -> anyhow::Result<()> {
    #[cfg(feature = "client-window")]
    {
        let mut args = std::env::args_os().skip(1);
        if args.next().is_some_and(|arg| arg == "--manage-client") {
            let args = args.collect::<Vec<_>>();
            return client_window::run(
                args.iter().any(|arg| arg == "--logs"),
                args.iter().any(|arg| arg == "--from-tray"),
            );
        }
    }
    wakezilla::tray::run()
}
