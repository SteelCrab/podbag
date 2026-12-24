//! `podbag check`: is this system ready for podbag? And `podbag checkpoint check`: can it
//! save containers?

use crate::image::report;

pub fn run(apparmor_profile: bool) -> i32 {
    if apparmor_profile {
        let exe = std::env::current_exe().and_then(std::fs::canonicalize);
        return match exe {
            Ok(path) => {
                print!("{}", podbag::envcheck::apparmor_profile(&path));
                0
            }
            Err(e) => report(&podbag::Error::io(
                "cannot find the podbag program",
                &e,
                "run podbag by its full path",
            )),
        };
    }
    check()
}

#[cfg(target_os = "linux")]
fn check() -> i32 {
    use podbag::envcheck::{evaluate, gather};
    show(&evaluate(&gather()), "run containers here")
}

#[cfg(target_os = "linux")]
pub fn checkpoint(container: Option<&str>) -> i32 {
    match podbag::checkpoint::check::run(container) {
        Ok(items) => show(
            &items,
            &format!("save {}", container.unwrap_or("containers here")),
        ),
        Err(e) => report(&e),
    }
}

/// Print the items and whether podbag can do `what`. Returns the exit code.
#[cfg(target_os = "linux")]
fn show(items: &[podbag::envcheck::Item], what: &str) -> i32 {
    let width = items.iter().map(|i| i.name.len()).max().unwrap_or(0);
    for i in items {
        println!("{:<5} {:<width$}  {}", i.level.label(), i.name, i.detail);
        if let Some(fix) = &i.fix {
            println!("      {:<width$}  fix: {fix}", "");
        }
    }
    let code = podbag::envcheck::exit_code(items);
    if code == 0 {
        println!("podbag can {what}");
    } else {
        println!("podbag cannot {what} until the failed items are fixed");
    }
    code
}

#[cfg(not(target_os = "linux"))]
fn check() -> i32 {
    report(&podbag::Error::new(
        podbag::ErrorKind::Unsupported,
        "cannot check this system",
        "podbag runs containers only on Linux",
        "run podbag check on Linux",
    ))
}

#[cfg(all(unix, not(target_os = "linux")))]
pub fn checkpoint(_container: Option<&str>) -> i32 {
    check()
}
