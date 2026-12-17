use crate::agent::control::LocalAgentRuntime;
use codex_protocol::SessionId;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;

pub(crate) fn is_spawned_agent(source: &SessionSource) -> bool {
    matches!(
        source,
        SessionSource::SubAgent(SubAgentSource::ThreadSpawn { .. })
    )
}

impl LocalAgentRuntime {
    pub(crate) fn fork_cache_route(
        &self,
        source: &SessionSource,
        fork_source: Option<SessionId>,
        saved_root: bool,
    ) -> Option<String> {
        if is_spawned_agent(source) {
            return self.saved_fork_route.get().map(ToString::to_string);
        }
        let parent = fork_source?;
        // Keep affinity on this live tree only. A resumed root starts on its own route.
        if saved_root {
            self.saved_fork_route.get_or_init(|| parent);
        }
        Some(parent.to_string())
    }
}
