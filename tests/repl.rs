use new_nu_parser::repl::{ReplHost, SubmissionOutcome};

#[test]
fn empty_submission_is_a_noop() {
    let mut host = ReplHost::new().expect("runtime context");
    assert_eq!(
        host.submit("  \n").expect("submission"),
        SubmissionOutcome::Empty
    );
}

#[test]
fn a_single_directory_path_uses_local_auto_cd() {
    let mut host = ReplHost::new().expect("runtime context");
    let target = std::env::temp_dir().join(format!("new-nu-repl-{}", std::process::id()));
    std::fs::create_dir_all(&target).expect("fixture directory");
    let before = host.engine().cwd(Some(host.stack())).expect("cwd");
    let before_text = before.to_string_lossy().into_owned();
    assert_eq!(
        host.submit(&target.to_string_lossy()).expect("auto cd"),
        SubmissionOutcome::Executed
    );
    assert_eq!(
        host.engine()
            .cwd(Some(host.stack()))
            .expect("cwd")
            .to_string_lossy(),
        target.to_string_lossy()
    );
    assert_eq!(
        host.stack()
            .get_env_var(host.engine(), "OLDPWD")
            .and_then(|v| v.as_str().ok()),
        Some(before_text.as_str())
    );
    let _ = std::fs::remove_dir(&target);
}

#[test]
fn strict_submission_executes_through_the_local_frontend() {
    let mut host = ReplHost::new().expect("runtime context");
    assert_eq!(
        host.submit("let answer = 41 + 1").expect("submission"),
        SubmissionOutcome::Executed
    );
    assert!(host.completion_session().variables().contains_key("answer"));
    assert!(
        host.stack()
            .get_env_var(host.engine(), "CMD_DURATION_MS")
            .is_some()
    );
    assert_eq!(
        host.stack()
            .get_env_var(host.engine(), "LAST_EXIT_CODE")
            .and_then(|v| v.as_int().ok()),
        Some(0)
    );
}

#[test]
fn top_level_variables_persist_between_submissions() {
    let mut host = ReplHost::new().expect("runtime context");
    host.submit("let answer = 41 + 1").expect("definition");
    assert_eq!(
        host.submit("$answer").expect("lookup"),
        SubmissionOutcome::Executed
    );
}

#[test]
fn row_predicates_preserve_seeded_variables_and_commands() {
    let mut host = ReplHost::new().expect("runtime context");
    host.submit("let threshold = 1").expect("definition");
    host.submit("def greater [n] { $n > $threshold }")
        .expect("command");
    host.submit("let selected = ([{a: 1} {a: 2}] | where a > $threshold)")
        .expect("row predicate");
    assert_eq!(
        host.submit("$env.NEW_NU_ROW_COUNT = ($selected | length)")
            .expect("lookup"),
        SubmissionOutcome::Executed
    );
    assert_eq!(
        host.stack()
            .get_env_var(host.engine(), "NEW_NU_ROW_COUNT")
            .and_then(|v| v.as_int().ok()),
        Some(1)
    );
    host.submit("[1 2] | any (greater $it)")
        .expect("captured command");
}

#[test]
fn exit_submission_returns_exit_outcome_without_terminating_the_test_process() {
    let mut host = ReplHost::new().expect("runtime context");
    assert_eq!(
        host.submit("exit 7").expect("exit submission"),
        SubmissionOutcome::Exit { code: 7 }
    );
    assert_eq!(
        host.stack()
            .get_env_var(host.engine(), "LAST_EXIT_CODE")
            .and_then(|value| value.as_int().ok()),
        Some(7)
    );
}

#[test]
fn custom_commands_persist_through_engine_registration() {
    let mut host = ReplHost::new().expect("runtime context");
    host.submit("def twice [x: int] { $x * 2 }")
        .expect("definition");
    assert_eq!(
        host.submit("twice 21").expect("call"),
        SubmissionOutcome::Executed
    );
}

#[test]
fn aliases_are_scoped_to_the_submitting_buffer_for_now() {
    let mut host = ReplHost::new().expect("runtime context");
    host.submit("alias say = print").expect("alias");
    let error = host
        .submit("say hello")
        .expect_err("alias is not runtime-registered yet");
    assert!(matches!(error.stage, "resolve" | "runtime"));
}

#[test]
fn failed_submission_does_not_register_a_runtime_block() {
    let mut host = ReplHost::new().expect("runtime context");
    let blocks = host.engine().num_blocks();
    assert!(host.submit("let =").is_err());
    assert_eq!(host.engine().num_blocks(), blocks);
}
