//! Sessões de agentes recebidas pelos avisos locais.

use std::path::Path;
use std::time::{Duration, Instant};

const ACTIVE_TTL: Duration = Duration::from_secs(3 * 3600);
const HISTORY_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_SESSIONS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Waiting,
    Working,
    Error,
    Done,
}

impl State {
    pub fn parse(state: &str, text: &str) -> Self {
        match state {
            "trabalhando" | "working" | "start" | "inicio" => Self::Working,
            "aguardando" | "waiting" | "precisa" => Self::Waiting,
            "erro" | "error" => Self::Error,
            _ if text.starts_with("precisa de você") => Self::Waiting,
            _ => Self::Done,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Waiting => "Aguardando",
            Self::Working => "Trabalhando",
            Self::Error => "Com erro",
            Self::Done => "Concluído",
        }
    }

    fn lifetime(self) -> Duration {
        match self {
            Self::Working | Self::Waiting => ACTIVE_TTL,
            _ => HISTORY_TTL,
        }
    }
}

pub struct Session {
    pub name: String,
    pub project: String,
    id: String,
    pub state: State,
    pub since: Instant,
    updated: Instant,
}

#[derive(Default)]
pub struct Sessions {
    list: Vec<Session>,
}

impl Sessions {
    pub fn update(&mut self, name: &str, project: &str, id: &str, state: State, now: Instant) -> bool {
        self.prune(now);
        let name: String = name.chars().take(90).collect();
        let project: String = project.chars().take(256).collect();
        let id: String = id.chars().take(128).collect();
        let changed = if let Some(s) = self
            .list
            .iter_mut()
            .find(|s| s.name == name && s.project == project && s.id == id)
        {
            let changed = s.state != state;
            if changed {
                s.state = state;
                s.since = now;
            }
            s.updated = now;
            changed
        } else {
            self.list.push(Session {
                name,
                project,
                id,
                state,
                since: now,
                updated: now,
            });
            true
        };
        self.list
            .sort_by(|a, b| a.state.cmp(&b.state).then_with(|| b.updated.cmp(&a.updated)));
        self.list.truncate(MAX_SESSIONS);
        changed
    }

    pub fn prune(&mut self, now: Instant) -> bool {
        let old = self.list.len();
        self.list
            .retain(|s| now.saturating_duration_since(s.updated) < s.state.lifetime());
        old != self.list.len()
    }

    pub fn list(&self) -> &[Session] {
        &self.list
    }

    pub fn counts(&self) -> (usize, usize) {
        let working = self.list.iter().filter(|s| s.state == State::Working).count();
        let waiting = self.list.iter().filter(|s| s.state == State::Waiting).count();
        (working, waiting)
    }
}

pub fn detect_project() -> Option<String> {
    let directory = std::env::current_dir().ok()?;
    let path = directory.ancestors().find(|p| p.join(".git").exists()).or_else(|| {
        directory.ancestors().find(|p| {
            ["Cargo.toml", "package.json", "pyproject.toml", "go.mod"]
                .iter()
                .any(|name| p.join(name).is_file())
        })
    })?;
    Some(path.to_string_lossy().into_owned())
}

pub fn project_label(project: &str) -> &str {
    Path::new(project).file_name().and_then(|p| p.to_str()).unwrap_or(project)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simultaneous_projects_and_waiting_are_independent() {
        let now = Instant::now();
        let mut m = Sessions::default();
        m.update("Codex", "VitralNT", "1", State::Working, now);
        m.update("Codex", "Loja", "1", State::Working, now);
        m.update("Codex", "VitralNT", "2", State::Working, now);
        m.update("Codex", "VitralNT", "1", State::parse("pronto", "precisa de você"), now);
        assert_eq!(m.counts(), (2, 1));
        assert_eq!(m.list()[0].state, State::Waiting);
        assert!(!m.prune(now + HISTORY_TTL));
        assert!(m.prune(now + ACTIVE_TTL));
    }
}
