//! 擬似端末の上で hermish を動かし、対話のときだけの動きを確かめる。

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};
use std::{fs, ptr, thread};

const TIMEOUT: Duration = Duration::from_secs(10);

struct Session {
    child: Child,
    terminal: File,
    output: Receiver<Vec<u8>>,
    /// 画面に出て、まだ `expect` が調べていない部分。
    unseen: String,
}

impl Session {
    fn start() -> Self {
        Self::start_in(Path::new("."))
    }

    fn start_in(dir: &Path) -> Self {
        Self::start_with(dir, || ())
    }

    /// `prepare` は、シェルになるプロセスの中で、始まる直前に呼ぶ。
    fn start_with(dir: &Path, prepare: fn()) -> Self {
        let (mut master, mut slave) = (0, 0);
        // SAFETY: 渡すポインタは有効で、使わない引数は NULL でよい。
        let result = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        assert_eq!(result, 0);
        // SAFETY: openpty が成功したので、どちらも自分が持つ有効な fd。
        let (terminal, slave) = unsafe { (File::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };

        let mut command = Command::new(env!("CARGO_BIN_EXE_hermish"));
        command
            .current_dir(dir)
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave));
        // SAFETY: fork と exec の間で呼ぶのは、非同期シグナル安全な関数だけ。
        unsafe {
            command.pre_exec(move || {
                // テストを背景で動かすと、無視する設定が伝わり、Ctrl-C が効かない。
                for signal in [libc::SIGINT, libc::SIGQUIT] {
                    libc::signal(signal, libc::SIG_DFL);
                }
                prepare();
                // Ctrl-C が届くように、この端末を制御端末にする。
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().unwrap();

        let mut reader = terminal.try_clone().unwrap();
        let (sender, output) = mpsc::channel();
        thread::spawn(move || {
            let mut buffer = [0; 1024];
            while let Ok(n @ 1..) = reader.read(&mut buffer) {
                if sender.send(buffer[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Session {
            child,
            terminal,
            output,
            unseen: String::new(),
        }
    }

    fn send(&mut self, keys: &str) {
        self.terminal.write_all(keys.as_bytes()).unwrap();
    }

    /// 画面に `expected` が出るまで待つ。その後ろに出たものは、次に調べる。
    fn expect(&mut self, expected: &str) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(start) = self.unseen.find(expected) {
                self.unseen.drain(..start + expected.len());
                return;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match self.output.recv_timeout(left) {
                Ok(bytes) => self.unseen.push_str(&String::from_utf8_lossy(&bytes)),
                Err(_) => panic!("expected {expected:?}, got {:?}", self.unseen),
            }
        }
    }

    fn exit_code(mut self) -> Option<i32> {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code();
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("the shell did not exit");
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn prompts_and_exits_on_ctrl_d() {
    let mut shell = Session::start();
    shell.expect("$ ");
    shell.send("false\n");
    shell.expect("\n$ ");
    shell.send("\x04");
    assert_eq!(shell.exit_code(), Some(1));
}

#[test]
fn unsupported_syntax_does_not_end_the_session() {
    let mut shell = Session::start();
    shell.expect("$ ");
    shell.send("echo $HOME\n");
    shell.expect("not supported yet: `$HOME`\r\n$ ");
    shell.send("exit 3\n");
    assert_eq!(shell.exit_code(), Some(3));
}

#[test]
fn a_wrong_exit_does_not_end_the_session() {
    let mut shell = Session::start();
    shell.expect("$ ");
    shell.send("exit 1 2; exit 7\n");
    shell.expect("too many arguments\r\n$ ");
    shell.send("exit abc\n");
    shell.expect("numeric argument required\r\n$ ");
    shell.send("exit\n");
    assert_eq!(shell.exit_code(), Some(2));
}

#[test]
fn a_read_only_variable_does_not_end_the_session() {
    let mut shell = Session::start();
    shell.expect("$ ");
    shell.send("readonly x; x=1; exit 7\n");
    shell.expect("\nhermish: x: is read-only\r\n$ ");
    shell.send("x=1 cat; exit 8\n");
    shell.expect("\nhermish: x: is read-only\r\n$ ");
    shell.send("exit\n");
    assert_eq!(shell.exit_code(), Some(2));
}

/// 行番号は、スクリプトの場所を探すためのもの。
#[test]
fn errors_do_not_name_a_line() {
    let mut shell = Session::start();
    shell.expect("$ ");
    shell.send("no-such-command\n");
    shell.expect("\nhermish: no-such-command: command not found\r\n$ ");
}

#[test]
fn prompts_for_the_rest_of_an_unfinished_command() {
    let mut shell = Session::start();
    shell.expect("$ ");
    shell.send("echo 'a\n");
    shell.expect("\n> ");
    shell.send("b'\n");
    shell.expect("\na\r\nb\r\n$ ");
    shell.send("exit\n");
    assert_eq!(shell.exit_code(), Some(0));
}

#[test]
fn ctrl_c_discards_an_unfinished_command() {
    let mut shell = Session::start();
    shell.expect("$ ");
    shell.send("exit 9 '\n");
    shell.expect("\n> ");
    shell.send("'\x03");
    shell.expect("^C\r\n$ ");
    shell.send("exit 4\n");
    assert_eq!(shell.exit_code(), Some(4));
}

#[test]
fn ctrl_d_ends_an_unfinished_command_but_not_the_shell() {
    let mut shell = Session::start();
    shell.expect("$ ");
    shell.send("(\n");
    shell.expect("\n> ");
    shell.send("\x04");
    shell.expect("unexpected end of input, expected a command\r\n$ ");
    shell.send("exit 5\n");
    assert_eq!(shell.exit_code(), Some(5));
}

#[test]
fn a_syntax_error_does_not_end_the_session() {
    let mut shell = Session::start();
    shell.expect("$ ");
    shell.send(")\n");
    shell.expect("hermish: syntax error: unexpected `)`\r\n$ ");
    shell.send("exit 6\n");
    assert_eq!(shell.exit_code(), Some(6));
}

#[test]
fn ctrl_c_discards_the_line_being_typed() {
    let mut shell = Session::start();
    shell.expect("$ ");
    shell.send("exit 9\x03");
    shell.expect("^C\r\n$ ");
    shell.send("exit 4\n");
    assert_eq!(shell.exit_code(), Some(4));
}

#[test]
fn ctrl_c_stops_the_running_command_but_not_the_shell() {
    let mut shell = Session::start();
    shell.expect("$ ");
    // `cat` が読み始めたとわかってから Ctrl-C を送る。
    shell.send("cat\n");
    shell.expect("cat\r\n");
    shell.send("ready\n");
    shell.expect("ready\r\nready\r\n");
    shell.send("\x03");
    shell.expect("^C\r\n$ ");
    shell.send("exit\n");
    assert_eq!(shell.exit_code(), Some(128 + libc::SIGINT));
}

#[test]
fn ctrl_c_stops_the_rest_of_the_list() {
    let mut shell = Session::start();
    shell.expect("$ ");
    shell.send("! cat || exit 9; exit 8\n");
    shell.expect("exit 8\r\n");
    shell.send("ready\n");
    shell.expect("ready\r\nready\r\n");
    shell.send("\x03");
    shell.expect("^C\r\n$ ");
    shell.send("exit\n");
    assert_eq!(shell.exit_code(), Some(128 + libc::SIGINT));
}

#[test]
fn ctrl_c_stops_the_whole_pipeline() {
    let mut shell = Session::start();
    shell.expect("$ ");
    shell.send("cat | cat; exit 9\n");
    shell.expect("exit 9\r\n");
    shell.send("ready\n");
    shell.expect("ready\r\nready\r\n");
    shell.send("\x03");
    shell.expect("^C\r\n$ ");
    shell.send("exit\n");
    assert_eq!(shell.exit_code(), Some(128 + libc::SIGINT));
}

/// 最後のコマンドが先に終わっていても、Ctrl-C で止まったコマンドがあれば、残りをやめる。
#[test]
fn ctrl_c_stops_the_list_when_only_an_earlier_command_was_running() {
    let mut shell = Session::start();
    shell.expect("$ ");
    for last in ["true", "sh -c 'trap \"exit 3\" INT; cat'"] {
        shell.send(&format!("cat | {last}; exit 9\n"));
        shell.expect("exit 9\r\n");
        // 始めている途中ではなく、`true` が終わるまで待ってから送る。
        thread::sleep(Duration::from_millis(100));
        shell.send("\x03");
        shell.expect("^C\r\n$ ");
    }
    shell.send("exit\n");
    assert_eq!(shell.exit_code(), Some(128 + libc::SIGINT));
}

/// 先頭のコマンドが、残りを始めている途中のシェルも含めて、全員に SIGINT を送る。
#[test]
fn an_interrupt_while_a_pipeline_is_starting_stops_all_of_it() {
    let mut shell = Session::start();
    shell.expect("$ ");
    let cats = "| cat ".repeat(50);
    for _ in 0..5 {
        shell.send(&format!("sh -c 'kill -INT 0' {cats}| sleep 30; exit 9\n"));
        shell.expect("exit 9\r\n");
        shell.expect("$ ");
    }
    shell.send("exit\n");
    assert_eq!(shell.exit_code(), Some(128 + libc::SIGINT));
}

/// コマンドが受け取って処理した SIGINT では、残りをやめない。
#[test]
fn an_interrupt_that_the_command_handled_does_not_stop_the_list() {
    let mut shell = Session::start();
    shell.expect("$ ");
    shell.send("sh -c 'trap : INT; kill -INT 0'; echo next | cat; exit 7\n");
    shell.expect("\nnext\r\n");
    assert_eq!(shell.exit_code(), Some(7));
}

/// パイプラインが処理した Ctrl-C を、次のコマンドへのものと取り違えない。
#[test]
fn an_interrupt_that_a_pipeline_handled_does_not_stop_the_next_command() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("handled_interrupt");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let mut shell = Session::start_in(&dir);
    shell.expect("$ ");
    // 右側が処理できるようになるのを待ってから、全員に送る。
    shell.send(
        "sh -c 'trap : INT; until test -e ready; do sleep 0.01; done; kill -INT 0' | \
         sh -c 'trap : INT; : >ready; read x'; sh -c 'echo ne\"\"xt'; exit 7\n",
    );
    shell.expect("\nnext\r\n");
    assert_eq!(shell.exit_code(), Some(7));
}

/// シェル自身が開いても、`fork` した子プロセスが開いても、同じように止まる。
#[test]
fn ctrl_c_stops_waiting_for_a_named_pipe() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("interrupted_fifo");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let mut shell = Session::start_in(&dir);
    shell.expect("$ ");
    shell.send("mkfifo p; echo made\n");
    shell.expect("\r\nmade\r\n$ ");
    for command in [
        "cat <p; exit 9",
        "cd . <p; exit 9",
        "exit 8 <p; exit 9",
        "cat <p | cat <p; exit 9",
    ] {
        shell.send(command);
        shell.send("\n");
        shell.expect("exit 9\r\n");
        // 開き始める前に届くと止められないので、少し待つ。
        thread::sleep(Duration::from_millis(100));
        shell.send("\x03");
        shell.expect("^C\r\n$ ");
    }
    shell.send("exit\n");
    assert_eq!(shell.exit_code(), Some(128 + libc::SIGINT));
}

/// シェルはハンドラを置いても、コマンドには受け継いだ設定を渡す(XCU 2.11)。
#[test]
fn commands_inherit_signals_ignored_before_the_shell() {
    let mut shell = Session::start_with(Path::new("."), || {
        // SAFETY: 無視するようにするだけで、ハンドラは置かない。
        unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
    });
    shell.expect("$ ");
    for command in [
        "sh -c 'kill $$; echo alive'",
        "sh -c 'kill $$; echo alive' | cat",
    ] {
        shell.send(command);
        shell.send("\n");
        shell.expect("\nalive\r\n$ ");
    }
}

/// `$((` が算術展開でないとわかるまでに、次の行まで読んでいる。
#[test]
fn lines_read_ahead_are_discarded_too() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("read_ahead");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("keep"), "").unwrap();

    let mut shell = Session::start_in(&dir);
    shell.expect("$ ");
    shell.send("echo $((: '((' ) )\nrm keep\necho b) c\n");
    shell.expect("expansion is not supported yet: `$((: '((' ) )`\r\n$ ");
    shell.send("exit 7\n");
    assert_eq!(shell.exit_code(), Some(7));
    assert!(dir.join("keep").exists());
}

#[test]
fn pasted_lines_after_unsupported_syntax_are_discarded() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("paste");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("keep"), "").unwrap();

    let mut shell = Session::start_in(&dir);
    shell.expect("$ ");
    shell.send("if false\nthen\nrm keep\nfi\n");
    shell.expect("not supported yet: `if`\r\n$ ");
    shell.send("exit 6\n");
    assert_eq!(shell.exit_code(), Some(6));
    assert!(dir.join("keep").exists());
}
