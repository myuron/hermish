//! ビルドした hermish を起動して、外から見える動きを確かめる。

use std::fs;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::Duration;

fn hermish() -> Command {
    Command::new(env!("CARGO_BIN_EXE_hermish"))
}

/// `script` を標準入力から流し込んで、終わるまで待つ。
fn run(command: &mut Command, script: &str) -> Output {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

fn stderr(output: &Output) -> &str {
    std::str::from_utf8(&output.stderr).unwrap()
}

/// テストごとの空のディレクトリ。パスはシンボリックリンクを含まない。
fn temp_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn write_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn runs_commands_in_order_until_eof() {
    let output = run(&mut hermish(), "echo one\n\n# comment\necho two  words");
    assert_eq!(stdout(&output), "one\ntwo words\n");
    // 対話でないときは、プロンプトを出さない。
    assert_eq!(stderr(&output), "");
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn commands_can_read_the_rest_of_standard_input() {
    let output = run(&mut hermish(), "cat\nhello\n");
    assert_eq!(stdout(&output), "hello\n");
}

/// コマンドが、標準入力をノンブロッキングのままにして終わることがある。
#[test]
fn reads_standard_input_that_was_left_non_blocking() {
    let (reader, mut writer) = std::io::pipe().unwrap();
    // SAFETY: 設定を変えるだけで、ポインタは渡さない。
    let result = unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
    assert_eq!(result, 0);
    let child = hermish()
        .stdin(reader)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // 先に読もうとするまで待つ。早すぎても、失敗を見逃すだけで、誤って失敗はしない。
    thread::sleep(Duration::from_millis(50));
    writer.write_all(b"echo late\n").unwrap();
    drop(writer);
    let output = child.wait_with_output().unwrap();
    assert_eq!(stdout(&output), "late\n");
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn eof_returns_the_last_status() {
    assert_eq!(run(&mut hermish(), "false\n").status.code(), Some(1));
    assert_eq!(run(&mut hermish(), "false\ntrue\n").status.code(), Some(0));
}

#[test]
fn exit_stops_the_shell() {
    let output = run(&mut hermish(), "exit 7\necho unreachable\n");
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(stdout(&output), "");

    assert_eq!(run(&mut hermish(), "false\nexit\n").status.code(), Some(1));

    for (script, message) in [
        ("exit abc\n", "numeric argument required"),
        ("exit 1 2\n", "too many arguments"),
    ] {
        let output = run(&mut hermish(), &format!("{script}echo unreachable\n"));
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(stdout(&output), "");
        assert!(stderr(&output).contains(message));
    }
}

#[test]
fn missing_command_is_127_and_the_shell_goes_on() {
    let output = run(&mut hermish(), "no-such-command\n");
    assert_eq!(output.status.code(), Some(127));
    assert_eq!(
        stderr(&output),
        "hermish: line 1: no-such-command: command not found\n"
    );

    let output = run(&mut hermish(), "no-such-command\necho still here\n");
    assert_eq!(stdout(&output), "still here\n");
}

#[test]
fn errors_name_the_line() {
    let script = "\n\\\necho a\n# b\ncd /no/such/dir\n./none 'c\nd'\nexit x\n";
    let output = run(&mut hermish(), script);
    assert_eq!(
        stderr(&output),
        "hermish: line 5: cd: /no/such/dir: No such file or directory\n\
         hermish: line 6: ./none: No such file or directory\n\
         hermish: line 8: exit: x: numeric argument required\n"
    );
}

/// いつも書き込みに失敗する `/dev/full` は、Linux にしかない。
#[cfg(target_os = "linux")]
#[test]
fn goes_on_when_an_error_cannot_be_written() {
    let mut child = hermish()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(fs::File::options().write(true).open("/dev/full").unwrap())
        .spawn()
        .unwrap();
    let script = b"no-such-command\ncd /no/such/dir\necho still here\n";
    child.stdin.take().unwrap().write_all(script).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(stdout(&output), "still here\n");
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn gets_the_status_even_when_started_with_sigchld_ignored() {
    let mut command = hermish();
    // SAFETY: fork と exec の間で呼ぶのは、非同期シグナル安全な関数だけ。
    unsafe {
        command.pre_exec(|| {
            libc::signal(libc::SIGCHLD, libc::SIG_IGN);
            Ok(())
        });
    }
    let output = run(&mut command, "false\n");
    assert_eq!(stderr(&output), "");
    assert_eq!(output.status.code(), Some(1));
}

/// 親から受け継いだシグナルの設定は、そのまま渡す(XCU 2.11)。
#[test]
fn commands_inherit_ignored_signals() {
    let dir = temp_dir("inherited_signals");
    write_script(&dir.join("pipe"), "#!/bin/sh\nkill -PIPE $$\necho alive\n");
    for (action, expected) in [(libc::SIG_IGN, "alive\n"), (libc::SIG_DFL, "")] {
        let mut command = hermish();
        command.current_dir(&dir);
        // SAFETY: fork と exec の間で呼ぶのは、非同期シグナル安全な関数だけ。
        unsafe {
            command.pre_exec(move || {
                libc::signal(libc::SIGPIPE, action);
                Ok(())
            });
        }
        assert_eq!(stdout(&run(&mut command, "./pipe\n")), expected);
    }
}

/// `/dev/null` などにつなぐと、出力が消えたことに誰も気づけない。
#[test]
fn commands_get_a_closed_descriptor_as_it_is() {
    let mut command = hermish();
    // SAFETY: fork と exec の間で呼ぶのは、非同期シグナル安全な関数だけ。
    unsafe {
        command.pre_exec(|| {
            libc::close(libc::STDOUT_FILENO);
            Ok(())
        });
    }
    let output = run(&mut command, "echo lost\n");
    assert_ne!(output.status.code(), Some(0));
    assert_ne!(stderr(&output), "");
}

#[test]
fn command_that_cannot_be_executed_is_126() {
    let dir = temp_dir("not_executable");
    fs::write(dir.join("plain"), "").unwrap();

    let output = run(hermish().current_dir(&dir), "./plain\n");
    assert_eq!(output.status.code(), Some(126));
    let output = run(hermish().env("PATH", &dir), "plain\n");
    assert_eq!(output.status.code(), Some(126));
}

#[test]
fn path_is_searched_in_order() {
    let dir = temp_dir("path_order");
    for name in ["a", "b"] {
        fs::create_dir(dir.join(name)).unwrap();
        write_script(
            &dir.join(name).join("tool"),
            &format!("#!/bin/sh\necho {name}\n"),
        );
    }
    let path = format!("{0}/b:{0}/a", dir.display());
    let output = run(hermish().env("PATH", path), "tool\n");
    assert_eq!(stdout(&output), "b\n");
}

#[test]
fn finds_standard_commands_without_path() {
    let output = run(hermish().env_clear(), "echo found\n");
    assert_eq!(stdout(&output), "found\n");

    // 空の PATH は、現在のディレクトリだけを探す。
    let output = run(hermish().env("PATH", ""), "echo found\n");
    assert_eq!(output.status.code(), Some(127));
}

/// 他人だけが実行できるファイルは、自分には実行できない。
#[test]
fn path_search_skips_files_the_user_cannot_execute() {
    // SAFETY: 何も変えず、失敗もしない。
    if unsafe { libc::geteuid() } == 0 {
        // root は、誰かが実行できるファイルなら実行できる。
        return;
    }
    let dir = temp_dir("path_permission");
    for (name, mode) in [("a", 0o611), ("b", 0o755)] {
        fs::create_dir(dir.join(name)).unwrap();
        let tool = dir.join(name).join("tool");
        fs::write(&tool, format!("#!/bin/sh\necho {name}\n")).unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(mode)).unwrap();
    }
    let path = format!("{0}/a:{0}/b", dir.display());
    let output = run(hermish().env("PATH", path), "tool\n");
    assert_eq!(stdout(&output), "b\n");
}

#[test]
fn command_killed_by_a_signal_is_128_plus_the_signal() {
    let dir = temp_dir("signal");
    write_script(&dir.join("die"), "#!/bin/sh\nkill -TERM $$\n");
    let output = run(hermish().current_dir(&dir), "./die\n");
    assert_eq!(output.status.code(), Some(128 + libc::SIGTERM));
}

#[test]
fn unsupported_syntax_stops_a_script_before_it_runs_anything_wrong() {
    let dir = temp_dir("unsupported");
    fs::write(dir.join("keep"), "").unwrap();
    let output = run(
        hermish().current_dir(&dir),
        "rm missing > keep\necho unreachable\n",
    );
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        stderr(&output),
        "hermish: line 1: redirection is not supported yet: `> keep`\n"
    );
    assert_eq!(stdout(&output), "");
    assert!(dir.join("keep").exists());
}

/// 1行目を見つからないコマンドとして流すと、囲まれた行が条件に関係なく実行される。
#[test]
fn unsupported_constructs_run_none_of_their_lines() {
    let dir = temp_dir("constructs");
    for script in [
        "if false\nthen\nrm keep\nfi\n",
        "while false\ndo\nrm keep\ndone\n",
        "for x in\ndo\nrm keep\ndone\n",
        "case a in\nb)\nrm keep\nesac\n",
        "function f {\nrm keep\n}\n",
        "{\nrm keep\n}\n",
        "sleep 0 &\nrm keep\n",
        "HOME=/\nrm keep\n",
        "set -e\nfalse\nrm keep\n",
        "return\nrm keep\n",
        "umask 077\nrm keep\n",
        "alias a=b\nrm keep\n",
        "rm keep; if false; then a; fi\n",
        "rm keep; echo $x\n",
        "rm keep && rm keep &\n",
        "rm keep || set -e\n",
        "f() {\nrm keep\n}\n",
        "cat <<E\na\nE\nrm keep\n",
        "echo $(rm keep)\nrm keep\n",
    ] {
        fs::write(dir.join("keep"), "").unwrap();
        let output = run(hermish().current_dir(&dir), script);
        assert!(dir.join("keep").exists(), "ran rm: {script}");
        assert_eq!(output.status.code(), Some(2), "{script}");
        assert!(stderr(&output).contains("not supported yet"), "{script}");
    }
}

#[test]
fn syntax_errors_stop_a_script_with_the_line_number() {
    let dir = temp_dir("syntax_error");
    for (script, message) in [
        (
            "echo one\n\n)\nrm keep\n",
            "line 3: syntax error: unexpected `)`",
        ),
        (
            "echo one\nif false\nthen\nrm keep\n",
            "line 2: syntax error: unexpected end of input, expected `fi`",
        ),
        (
            "echo one\n[[ a ]]\nrm keep\n",
            "line 2: `[[` is not supported yet",
        ),
    ] {
        fs::write(dir.join("keep"), "").unwrap();
        let output = run(hermish().current_dir(&dir), script);
        assert_eq!(stderr(&output), format!("hermish: {message}\n"));
        assert_eq!(stdout(&output), "one\n", "{script}");
        assert_eq!(output.status.code(), Some(2), "{script}");
        assert!(dir.join("keep").exists(), "ran rm: {script}");
    }
}

/// `a` は成功、`x` は失敗するコマンドを表す。実行したコマンドと、終了ステータスを比べる。
#[test]
fn lists_run_from_left_to_right() {
    let dir = temp_dir("lists");
    write_script(&dir.join("a"), "#!/bin/sh\nprintf a\n");
    write_script(&dir.join("x"), "#!/bin/sh\nprintf x\nexit 3\n");
    for (script, ran, status) in [
        ("a; x; a", "axa", 0),
        ("a; x;", "ax", 3),
        ("a && x && a", "ax", 3),
        ("x && a", "x", 3),
        // 優先順位は同じで、左から順に結び付く。
        ("x && a || a", "xa", 0),
        ("a || x && a", "aa", 0),
        ("x || x; a", "xxa", 0),
        ("a &&\n\n  x ||\na", "axa", 0),
        ("! a", "a", 1),
        ("! x", "x", 0),
        ("! a || x", "ax", 3),
        ("! x && a", "xa", 0),
        ("no-such-command || a", "a", 0),
        ("x; exit; a", "x", 3),
        ("a && exit 4 || a", "a", 4),
        ("! exit 5", "", 5),
        ("cd /no/such/dir || a", "a", 0),
    ] {
        let output = run(hermish().env("PATH", &dir), script);
        assert_eq!(stdout(&output), ran, "{script}");
        assert_eq!(output.status.code(), Some(status), "{script}");
    }
}

#[test]
fn errors_name_the_line_inside_a_list() {
    let output = run(&mut hermish(), "true; x1; true &&\nx2; x3\n");
    assert_eq!(
        stderr(&output),
        "hermish: line 1: x1: command not found\n\
         hermish: line 2: x2: command not found\n\
         hermish: line 2: x3: command not found\n"
    );
}

#[test]
fn quoted_words_are_passed_as_written() {
    let output = run(
        &mut hermish(),
        "printf '<%s>' 'a  b' \"c 'd'\" e\\ f '' '*' $'\\t' 'g\nh' i\\\nj\n",
    );
    assert_eq!(stderr(&output), "");
    assert_eq!(stdout(&output), "<a  b><c 'd'><e f><><*><\t><g\nh><ij>");
}

#[test]
fn quoting_a_name_still_finds_the_command() {
    let output = run(&mut hermish(), "'cd' /\n\\/bin/pwd\n\"exit\" 3\n");
    assert_eq!(stdout(&output), "/\n");
    assert_eq!(output.status.code(), Some(3));

    // 引用すると予約語ではなくなるので、普通のコマンドとして探す。
    let output = run(&mut hermish(), "'if'\n''\n");
    assert_eq!(
        stderr(&output),
        "hermish: line 1: if: command not found\nhermish: line 2: : command not found\n"
    );
}

#[test]
fn arguments_are_rejected() {
    let output = run(hermish().args(["-c", "echo hi"]), "");
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(stdout(&output), "");
}

#[test]
fn cd_moves_the_shell_and_its_children() {
    let dir = temp_dir("cd");
    fs::create_dir(dir.join("sub")).unwrap();
    let output = run(
        hermish().current_dir(&dir).env("HOME", &dir),
        "cd sub\n/bin/pwd\nprintenv PWD\nprintenv OLDPWD\ncd -\ncd sub/../sub/.\nprintenv PWD\ncd\nprintenv PWD\n",
    );
    let home = dir.display();
    assert_eq!(stderr(&output), "");
    assert_eq!(
        stdout(&output),
        format!("{home}/sub\n{home}/sub\n{home}\n{home}\n{home}/sub\n{home}\n")
    );
}

#[test]
fn cd_dot_dot_leaves_a_symlink_the_way_it_was_entered() {
    let dir = temp_dir("cd_symlink");
    fs::create_dir_all(dir.join("real/deep")).unwrap();
    symlink(dir.join("real/deep"), dir.join("link")).unwrap();
    let output = run(
        hermish().current_dir(&dir),
        "cd link\nprintenv PWD\ncd ..\n/bin/pwd\n",
    );
    assert_eq!(stdout(&output), format!("{0}/link\n{0}\n", dir.display()));
}

#[test]
fn failed_cd_stays_where_it_was() {
    let dir = temp_dir("cd_failure");
    fs::write(dir.join("file"), "").unwrap();
    for bad in ["cd missing", "cd file", "cd missing/..", "cd a b", "cd -x"] {
        let output = run(hermish().current_dir(&dir), &format!("{bad}\n"));
        assert_eq!(output.status.code(), Some(1), "{bad}");
        assert!(
            stderr(&output).starts_with("hermish: line 1: cd: "),
            "{bad}"
        );

        let output = run(hermish().current_dir(&dir), &format!("{bad}\n/bin/pwd\n"));
        assert_eq!(stdout(&output), format!("{}\n", dir.display()), "{bad}");
    }

    let output = run(hermish().env_remove("HOME"), "cd\n");
    assert_eq!(stderr(&output), "hermish: line 1: cd: HOME not set\n");
}

#[test]
fn cd_leaves_a_directory_that_has_been_removed() {
    let dir = temp_dir("cd_removed");
    let home = dir.display();
    for (command, destination) in [("cd /", "/".to_owned()), ("cd", home.to_string())] {
        fs::create_dir(dir.join("gone")).unwrap();
        let output = run(
            hermish().current_dir(dir.join("gone")).env("HOME", &dir),
            &format!("rmdir {home}/gone\n{command}\n/bin/pwd\nprintenv OLDPWD\n"),
        );
        assert_eq!(stderr(&output), "", "{command}");
        assert_eq!(
            stdout(&output),
            format!("{destination}\n{home}/gone\n"),
            "{command}"
        );
    }
}

/// ビルド用のディレクトリを作り直したときなど、同じ名前の別物になった場合。
#[test]
fn cd_dot_enters_a_directory_that_has_been_recreated() {
    let dir = temp_dir("cd_recreated");
    let work = dir.join("work");
    fs::create_dir(&work).unwrap();
    let path = work.display();
    let output = run(
        hermish().current_dir(&work),
        &format!("rmdir {path}\nmkdir {path}\ncd .\ntouch made\n"),
    );
    assert_eq!(stderr(&output), "");
    assert!(work.join("made").exists());
}
