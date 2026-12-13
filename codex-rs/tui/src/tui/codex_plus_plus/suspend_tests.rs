use super::*;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use pretty_assertions::assert_eq;

#[test]
fn only_distinct_presses_inside_the_quit_interval_confirm() {
    let confirmation = Confirmation::default();
    let key = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL);
    let press = Event::Key(key);
    let now = Instant::now();
    assert_eq!(confirmation.observe(&press, now), Action::Hint);
    let expiry = now + QUIT_SHORTCUT_TIMEOUT;
    assert_eq!(confirmation.observe(&press, expiry), Action::Hint);
    for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
        let event = Event::Key(KeyEvent { kind, ..key });
        assert_eq!(confirmation.observe(&event, expiry), Action::Ignore);
    }
    assert_eq!(confirmation.observe(&press, expiry), Action::Suspend);
    assert_eq!(confirmation.observe(&press, expiry), Action::Hint);
}

#[test]
fn paste_cancels_pending_suspend() {
    let confirmation = Confirmation::default();
    let press = Event::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
    let now = Instant::now();
    assert_eq!(confirmation.observe(&press, now), Action::Hint);
    assert_eq!(
        confirmation.observe(&Event::Paste("draft".into()), now),
        Action::Forward
    );
    assert_eq!(confirmation.observe(&press, now), Action::Hint);
}
