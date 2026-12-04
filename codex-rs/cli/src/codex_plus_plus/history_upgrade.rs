use codex_core::config::ConfigBuilder;

/// Resolve the installation's global history target without opening history or auth.
pub(crate) async fn print_target() -> anyhow::Result<()> {
    let config = ConfigBuilder::default()
        .without_project_context()
        .build()
        .await?;
    println!("{}", config.sqlite.thread_history_db_path().display());
    Ok(())
}
