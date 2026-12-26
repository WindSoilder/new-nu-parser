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
fn strict_submission_executes_through_the_local_frontend() {
    let mut host = ReplHost::new().expect("runtime context");
    assert_eq!(
        host.submit("let answer = 41 + 1").expect("submission"),
        SubmissionOutcome::Executed
    );
    assert!(host.completion_session().variables().contains_key("answer"));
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
