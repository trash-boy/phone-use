use super::*;
use phone_use_tasks::{TaskPhase, TaskState};
#[test]
fn retention_does_not_evict_a_long_running_task() {
    let dir = tempfile::tempdir().unwrap();
    let mut history = History::open(dir.path()).unwrap();
    let mut task = TaskState::new("active".into(), "goal", None, vec![], false);
    let active = Receipt::capture("device", &task);
    task.state = TaskPhase::Completed;
    let mut rows: Vec<_> = (0..FINISHED + 3)
        .map(|i| {
            task.id = i.to_string();
            Receipt::capture("device", &task)
        })
        .collect();
    rows.push(active);
    history.commit(rows).unwrap();
    assert_eq!(history.rows.len(), FINISHED + 1);
    assert_eq!(history.rows.last().unwrap().id, "active");
    assert_eq!(history.rows[0].id, "0");
}
