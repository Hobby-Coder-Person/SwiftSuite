//! Pin a folder or drive to Home and take it off again, printing Home each time.
//! Usage: pins <path>, for a path that is not on Home yet.
use swiftexplorer::{model::HOME, shell};
fn home() -> Vec<String> {
    let mut v = vec![];
    let _ = shell::Pidl::parse(HOME).and_then(|p| {
        shell::each_virtual(&p, &[], &mut |_, _, i| {
            if i.folder {
                v.push(i.parse);
            }
            true
        })
    });
    v
}
fn main() {
    shell::com_init();
    let p = std::env::args().nth(1).expect("a path");
    let before = home();
    assert!(!before.iter().any(|x| x.eq_ignore_ascii_case(&p)), "already on Home, left alone");
    let on = shell::Pidl::parse(&p).and_then(|i| shell::invoke_verb(Default::default(), &[i], "pintohome"));
    println!("pin: {on:?}, on Home: {}", home().contains(&p));
    let old = shell::Pidl::parse(&p).and_then(|i| shell::invoke_verb(Default::default(), &[i], "unpinfromhome"));
    println!("old way: {old:?}, still on Home: {}", home().contains(&p));
    println!("new way: {:?}, still on Home: {}", shell::unpin(&p), home().contains(&p));
    println!("Home as before: {}", home() == before);
}
