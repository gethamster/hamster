//! Thread-scoped fake systemd; tests never touch the host's services or permissions.
use super::*;
use std::cell::RefCell;
#[derive(Default)]
struct Fake {
    commands: Vec<Vec<String>>,
    failed: Option<String>,
    inactive: Option<String>,
    interrupt_after_start: Option<String>,
}
thread_local! { static FAKE:RefCell<Option<Fake>>=const { RefCell::new(None) }; }
pub(crate) struct Guard;
impl Guard {
    pub fn new() -> Self {
        FAKE.with(|f| *f.borrow_mut() = Some(Fake::default()));
        Self
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        FAKE.with(|f| *f.borrow_mut() = None);
    }
}
pub(crate) fn enabled() -> bool {
    FAKE.with(|f| f.borrow().is_some())
}
pub(super) fn commands() -> Vec<Vec<String>> {
    FAKE.with(|f| f.borrow().as_ref().unwrap().commands.clone())
}
pub(super) fn fail(unit: &str) {
    FAKE.with(|f| f.borrow_mut().as_mut().unwrap().failed = Some(unit.into()));
}
pub(super) fn inactive(unit: &str) {
    FAKE.with(|f| f.borrow_mut().as_mut().unwrap().inactive = Some(unit.into()));
}
pub(super) fn interrupt_after_start(unit: &str) {
    FAKE.with(|f| f.borrow_mut().as_mut().unwrap().interrupt_after_start = Some(unit.into()));
}
pub(super) fn systemctl(args: &[&str]) -> Option<Result<String>> {
    FAKE.with(|f| {
        let mut fake = f.borrow_mut();
        let fake = fake.as_mut()?;
        fake.commands
            .push(args.iter().map(|v| (*v).to_owned()).collect());
        if fake.failed.as_deref().is_some_and(|v| args.contains(&v)) {
            return Some(Err(anyhow::anyhow!("injected systemd failure")));
        }
        if args.first() == Some(&"start") && fake.inactive.as_deref() == args.get(1).copied() {
            fake.inactive = None;
        }
        if args.first() == Some(&"start")
            && fake.interrupt_after_start.as_deref() == args.get(1).copied()
        {
            fake.interrupt_after_start = None;
            panic!("simulated interruption after native service start");
        }
        if args.first() == Some(&"show") {
            let inactive = fake.inactive.as_deref().is_some_and(|v| args.contains(&v));
            Some(Ok(if inactive {
                "ActiveState=inactive\nSubState=dead\nMainPID=0\nNRestarts=2\n"
            } else {
                "ActiveState=active\nSubState=running\nMainPID=123\nNRestarts=0\n"
            }
            .into()))
        } else {
            Some(Ok(String::new()))
        }
    })
}
