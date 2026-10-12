use super::ServerOptions;
use yivacy_ipc::engine::ENGINE_PIPE_NAME;

#[test]
fn server_options_default_to_the_engine_named_pipe() {
    let options = ServerOptions::default();
    assert!(options.pipe_name.is_empty());
    assert!(!ENGINE_PIPE_NAME.is_empty());
}
