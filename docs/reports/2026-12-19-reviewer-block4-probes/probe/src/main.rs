
use gorca_config::{InputProfileEdit, InputMode, ProfileKey, edit_input_profiles};
use gorca_diag::Redactor;
use gorca_diag::redact::redact;

fn main() {
    let r = Redactor::new(Some("/home/u"), Some("u"), Some("host"));
    let cases = [
        "я тест password=hunter2",
        "привет мир и пароль",
        "密码密码 password=x",
        "обычная строка без ключей",
        "password=hunter2",
    ];
    for c in cases {
        let res = std::panic::catch_unwind(|| redact(c, &r));
        match res {
            Ok(v) => println!("REDACT OK  {:?} -> {:?}", c, v),
            Err(e) => {
                let msg = e.downcast_ref::<String>().cloned()
                    .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_default();
                println!("REDACT PANIC {:?} -> {}", c, msg);
            }
        }
    }

    let orig = r#"schema = 2

[[input.profile]]
app = "a"
mode = "pin-focus"

[[input.profile]]
app = "a"
mode = "addon-keys-off"

[[input.profile]]
app = "x"
mode = "pin-focus"
"#;
    let key = ProfileKey::app("a").expect("key");
    let edit = InputProfileEdit::Set(key, InputMode::AddonKeysOff);
    let out = edit_input_profiles(orig, &edit).expect("edit");
    println!("PROFILE CASE1 (\n{}\n)", out.text);
    let orig2 = r#"schema = 2

[[input.profile]]
app = "a"
mode = "pin-focus"

[[input.profile]]
app = "a"
mode = "addon-keys-off"
"#;
    let edit2 = InputProfileEdit::Set(ProfileKey::app("a").expect("key"), InputMode::PinFocus);
    let out2 = edit_input_profiles(orig2, &edit2).expect("edit2");
    println!("PROFILE CASE2 (\n{}\n)", out2.text);
    backup_probe();
}

#[allow(dead_code)]
fn backup_probe() {
    use gorca_daemon::{InputAction, InputCmd};
    let dir = std::env::temp_dir().join(format!("block4-probe-backup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("gorca.toml");
    let original = "schema = 1\n\n[[input.profile]]\napp = \"x\"\nmode = \"pin-focus\"\n";
    std::fs::write(&path, original).unwrap();
    let cmd = InputCmd {
        action: InputAction::ResetKey("x".into()),
        config_path: Some(path.clone()),
    };
    let (text, ok) = gorca_daemon::run_input_cmd(&cmd, None);
    println!("BACKUP PROBE ok={ok} out={text:?}");
    println!("BACKUP PROBE bak-v1 exists={} final={:?}", path.with_extension("toml.bak-v1").exists(), std::fs::read_to_string(&path).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}
