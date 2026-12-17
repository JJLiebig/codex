use crate::CodexThread;
use crate::agent::control::LocalAgentRuntime;
use codex_history::InitialHistory;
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
    pub(crate) fn inherit_fork_route(
        &self,
        source: Option<&CodexThread>,
        kind: &SessionSource,
        history: &InitialHistory,
    ) {
        // A live fork can still be using its parent's route instead of its persisted ID.
        let runtime = source.map(|thread| &thread.session.services.local_agent_runtime);
        if matches!(history, InitialHistory::Forked(_))
            && !kind.is_non_root_agent()
            && let Some(route) = runtime.and_then(|tree| tree.saved_fork_route.get())
        {
            self.saved_fork_route.get_or_init(|| *route);
        }
    }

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
        Some(self.saved_fork_route.get().unwrap_or(&parent).to_string())
    }
}
