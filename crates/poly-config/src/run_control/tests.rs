use std::time::{Duration, Instant};

use super::*;

#[test]
fn a_default_control_never_stops() {
    assert_eq!(RunControl::default().check(), Ok(()));
}

#[test]
fn cancel_is_seen_by_every_clone() {
    let control = RunControl::default();
    let clone = control.clone();
    clone.cancel();
    assert_eq!(control.check(), Err(Stopped::Cancelled));
}

#[test]
fn cancel_from_another_thread_is_seen() {
    let control = RunControl::default();
    let remote = control.clone();
    std::thread::spawn(move || remote.cancel()).join().expect("thread");
    assert_eq!(control.check(), Err(Stopped::Cancelled));
}

#[test]
fn a_past_deadline_stops_with_deadline_exceeded() {
    let control = RunControl::default().with_deadline(Instant::now());
    assert_eq!(control.check(), Err(Stopped::DeadlineExceeded));
}

#[test]
fn a_future_deadline_does_not_stop_yet() {
    let control = RunControl::default().with_deadline(Instant::now() + Duration::from_secs(3600));
    assert_eq!(control.check(), Ok(()));
}

#[test]
fn a_short_deadline_expires() {
    let control = RunControl::default().with_deadline(Instant::now() + Duration::from_millis(20));
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(control.check(), Err(Stopped::DeadlineExceeded));
}

#[test]
fn cancellation_wins_over_an_expired_deadline() {
    let control = RunControl::default().with_deadline(Instant::now());
    control.cancel();
    assert_eq!(control.check(), Err(Stopped::Cancelled));
}

#[test]
fn a_deadline_belongs_to_the_clone_it_was_set_on() {
    let base = RunControl::default();
    let timed = base.clone().with_deadline(Instant::now());
    assert_eq!(base.check(), Ok(()));
    assert_eq!(timed.check(), Err(Stopped::DeadlineExceeded));
}

#[test]
fn groups_are_held_per_control_and_taken_once() {
    let mine = RunControl::default();
    let other = RunControl::default();
    mine.register_group(10);
    mine.register_group(11);
    other.register_group(20);
    mine.unregister_group(11);
    assert_eq!(mine.take_groups(), BTreeSet::from([10]));
    assert!(mine.take_groups().is_empty());
    assert_eq!(other.take_groups(), BTreeSet::from([20]));
}

#[test]
fn the_stop_error_downcasts_to_the_reason_and_the_count() {
    let error = stopped_after(Stopped::DeadlineExceeded, 7);
    assert_eq!(error.downcast_ref::<Stopped>(), Some(&Stopped::DeadlineExceeded));
    assert_eq!(error.downcast_ref::<FilesExamined>(), Some(&FilesExamined(7)));
    assert_eq!(error.to_string(), "run stopped after examining 7 file(s)");
}
