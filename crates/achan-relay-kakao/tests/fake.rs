//! The rehearsal with the manager that keeps its services in one file.
use super::*;

type Subject = FakeManager;
const CANNOT: [(&str, &str); 0] = [];

fn manage(root: &Path) -> Result<Subject> {
    FakeManager::open(root)
}

#[allow(clippy::duplicate_mod)] // Every case runs once for each manager.
#[path = "rollback.rs"]
mod cases;
