#![cfg(feature = "plugin")]

use new_nu_parser::{plugins::PluginOptions, repl::ReplHost};
use nu_protocol::Value;
use std::{
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Registry(PathBuf);

impl Registry {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!(
            "new-nu-plugin-host-{}-{}.msgpackz",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )))
    }

    fn options(&self) -> PluginOptions {
        PluginOptions {
            registry: Some(self.0.clone()),
            executables: vec![],
        }
    }
}

impl Drop for Registry {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn inc() -> Option<PathBuf> {
    let path = std::env::var_os("NU_PLUGIN_INC").map(PathBuf::from);
    if path.is_none() {
        eprintln!("Set NU_PLUGIN_INC to run the real sibling plugin host checks");
    }
    path
}

#[test]
fn new_registry_path_is_ready_for_registration_without_creating_a_file() {
    let registry = Registry::new();
    let host = ReplHost::with_plugins(&registry.options()).expect("configured host");
    assert_eq!(host.engine().plugin_path.as_ref(), Some(&registry.0));
    assert!(!registry.0.exists());
    assert!(
        host.complete("plugin a", 8)
            .iter()
            .any(|c| c.replacement == "add")
    );
}

#[test]
fn repl_registers_imports_executes_and_reloads_a_real_sibling_plugin() {
    let Some(plugin) = inc() else {
        return;
    };
    let registry = Registry::new();
    {
        let mut host = ReplHost::with_plugins(&registry.options()).unwrap();
        host.submit(&format!("plugin add '{}'", plugin.display()))
            .expect("registration");
        assert!(registry.0.is_file());
        assert!(
            host.engine().find_decl(b"inc", &[]).is_none(),
            "add only updates disk"
        );
        let before = host.engine().num_decls();
        assert!(
            host.submit("plugin use inc; let bad: int = 'wrong'")
                .is_err()
        );
        assert_eq!(
            host.engine().num_decls(),
            before,
            "failed compilation cannot publish imports"
        );
        host.submit("plugin use inc; let answer = (41 | inc)")
            .expect("import and call");
        assert_eq!(
            host.completion_session().variables()["answer"].value,
            Some(Value::test_int(42))
        );
        assert!(
            host.complete("in", 2)
                .iter()
                .any(|c| c.replacement == "inc")
        );
        host.submit("plugin stop inc").expect("stop process");
        host.submit("let again = (1 | inc)")
            .expect("restart process");
        assert_eq!(
            host.completion_session().variables()["again"].value,
            Some(Value::test_int(2))
        );
    }
    let mut host = ReplHost::with_plugins(&registry.options()).expect("load cached registry");
    host.submit("let restarted = (8 | inc)")
        .expect("cached command call");
    assert_eq!(
        host.completion_session().variables()["restarted"].value,
        Some(Value::test_int(9))
    );
}

#[test]
fn cli_accepts_executables_and_persistent_registry_registration() {
    let Some(plugin) = inc() else {
        return;
    };
    let bin = env!("CARGO_BIN_EXE_new-nu-parser");
    let direct = Command::new(bin)
        .arg("--plugins")
        .arg(&plugin)
        .args(["-c", "41 | inc"])
        .output()
        .unwrap();
    assert!(
        direct.status.success(),
        "{}",
        String::from_utf8_lossy(&direct.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&direct.stdout).trim(), "42");
    let registry = Registry::new();
    let added = Command::new(bin)
        .arg("--plugin-config")
        .arg(&registry.0)
        .arg("-c")
        .arg(format!("plugin add '{}'", plugin.display()))
        .output()
        .unwrap();
    assert!(
        added.status.success(),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );
    let used = Command::new(bin)
        .arg("--plugin-config")
        .arg(&registry.0)
        .args(["-c", "plugin use inc; 41 | inc"])
        .output()
        .unwrap();
    assert!(
        used.status.success(),
        "{}",
        String::from_utf8_lossy(&used.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&used.stdout).trim(), "42");
}

#[test]
fn repl_import_paths_follow_the_current_stack_directory() {
    let Some(plugin) = inc() else {
        return;
    };
    let directory = std::env::temp_dir().join(format!(
        "new-nu-plugin-cwd-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&directory).unwrap();
    let registry = Registry(directory.join("plugins.msgpackz"));
    let mut host = ReplHost::new().unwrap();
    host.submit(&format!(
        "plugin add --plugin-config '{}' '{}'",
        registry.0.display(),
        plugin.display()
    ))
    .unwrap();
    host.submit(&directory.to_string_lossy())
        .expect("change directory");
    host.submit("plugin use inc --plugin-config plugins.msgpackz; let result = (3 | inc)")
        .expect("relative registry in current directory");
    assert_eq!(
        host.completion_session().variables()["result"].value,
        Some(Value::test_int(4))
    );
    drop(host);
    drop(registry);
    std::fs::remove_dir(directory).unwrap();
}
