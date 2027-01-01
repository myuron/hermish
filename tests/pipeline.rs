//! パイプライン(XCU 2.9.2)の動きを、外から確かめる。

mod common;

use std::fs;
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::time::{Duration, Instant};

use common::{hermish, run, run_in, stderr, stdout, temp_dir, write_script};

#[test]
fn output_flows_to_the_next_command() {
    let dir = temp_dir("pipeline");
    write_script(&dir.join("both"), "#!/bin/sh\necho out\necho err >&2\n");
    for (script, out, err) in [
        ("echo a | cat", "a\n", ""),
        ("echo a |\n\n cat | cat | cat", "a\n", ""),
        ("printf 'b\\na\\n' | sort && echo c | cat", "a\nb\nc\n", ""),
        // パイプにつないでから、リダイレクトを行う。
        ("./both 2>&1 | sort", "err\nout\n", ""),
        ("./both 2>&1 >f | sort; cat f", "err\nout\n", ""),
        ("./both 3>&1 1>&2 2>&3 | sed 's/^/>/'", ">err\n", "out\n"),
        ("echo a >f | cat; cat f", "a\n", ""),
        ("echo a | cat <<E\nb\nE", "b\n", ""),
        ("cat <<A | cat - 3<<B\n1\nA\n2\nB", "1\n", ""),
        (">f | echo a", "a\n", ""),
    ] {
        let (stdout, stderr, status) = run_in(&dir, script);
        assert_eq!((&*stdout, &*stderr, status), (out, err, 0), "{script}");
    }
}

#[test]
fn the_last_command_decides_the_status() {
    let dir = temp_dir("pipeline_status");
    write_script(&dir.join("x3"), "#!/bin/sh\nexit 3\n");
    write_script(&dir.join("term"), "#!/bin/sh\nkill -TERM $$\n");
    for (script, status) in [
        ("./x3 | true", 0),
        ("true | ./x3", 3),
        ("! true | ./x3", 0),
        ("! ./x3 | true", 1),
        ("true | ./term", 128 + libc::SIGTERM),
        ("true | no-such-command", 127),
        ("true | ./.", 126),
        ("true | true <none", 1),
        ("no-such-command | true <none | true", 0),
        ("true | exit 4", 4),
        ("true | cd /no/such/dir", 1),
        ("true | exit 4 <none", 1),
        ("./x3; true | exit", 3),
    ] {
        let (stdout, _, code) = run_in(&dir, script);
        assert_eq!((&*stdout, code), ("", status), "{script}");
    }
}

/// パイプラインのコマンドは、どれもサブシェルの中で動く(XCU 2.13)。
#[test]
fn builtins_in_a_pipeline_do_not_change_the_shell() {
    let dir = temp_dir("pipeline_builtin");
    let here = format!("{}\n", dir.display());
    let (stdout, stderr, _) = run_in(
        &dir,
        "cd / | cd /\nexit 1 | exit 2\n/bin/pwd\ncd /\ncd - | cat\n/bin/pwd",
    );
    assert_eq!((stdout, &*stderr), (format!("{here}{here}/\n"), ""));
}

/// 途中が失敗しても、前のコマンドは SIGPIPE で、後ろのコマンドは入力の終わりで終わる。
#[test]
fn a_failure_in_the_middle_stops_the_rest() {
    let dir = temp_dir("pipeline_failure");
    for (middle, message) in [
        ("no-such-command", "no-such-command: command not found"),
        ("cat <none", "none: No such file or directory"),
        ("cat >&9", "9: Bad file descriptor"),
        (
            "cd /no/such/dir",
            "cd: /no/such/dir: No such file or directory",
        ),
    ] {
        let script = format!("yes |\n{middle} | cat; echo done");
        let (stdout, stderr, _) = run_in(&dir, &script);
        assert_eq!(stdout, "done\n", "{script}");
        assert_eq!(stderr, format!("hermish: line 2: {message}\n"), "{script}");
    }
}

#[test]
fn a_writer_stops_when_nobody_reads() {
    let (stdout, stderr, status) = run_in(".".as_ref(), "yes | yes | head -n 1\nyes | true");
    assert_eq!((&*stdout, &*stderr, status), ("y\n", "", 0));
}

#[test]
fn large_data_goes_through() {
    let dir = temp_dir("pipeline_large");
    let data: String = (0..1_000_000).map(|i| format!("{i}\n")).collect();
    fs::write(dir.join("in"), &data).unwrap();
    let pipeline = format!("cat in {} >out", "| cat".repeat(50));
    assert_eq!(run_in(&dir, &pipeline), ("".into(), "".into(), 0));
    assert!(fs::read_to_string(dir.join("out")).unwrap() == data);

    let here_doc = format!("cat <<E | cat | cat >out\n{data}E\n");
    fs::write(dir.join("script"), here_doc).unwrap();
    let status = hermish()
        .current_dir(&dir)
        .stdin(fs::File::open(dir.join("script")).unwrap())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(fs::read_to_string(dir.join("out")).unwrap() == data);
}

/// シェル自身がエラーを書くとき、それを読むコマンドは、まだ始まっていない。
#[test]
fn a_long_error_does_not_fill_the_pipe() {
    let dir = temp_dir("pipeline_long_error");
    let name = "a".repeat(100_000);
    for script in [
        format!("{name} 2>&1 | cat; echo done"),
        format!("./{name} 2>&1 | cat; echo done"),
        format!("cat 2>&1 <{name} | cat; echo done"),
    ] {
        let (stdout, stderr, status) = run_in(&dir, &script);
        assert!(stdout.starts_with("hermish: line 1: "));
        assert!(stdout.len() < 2000 && stdout.ends_with("\ndone\n"));
        assert_eq!((&*stderr, status), ("", 0));
    }
}

/// 代入の誤りは、リダイレクトのあとに出る。とても長くても、読む相手がいる。
#[test]
fn a_long_assignment_error_reaches_the_next_command() {
    let dir = temp_dir("pipeline_long_assignment_error");
    let name = "a".repeat(100_000);
    let script = format!("readonly {name}=1; {name}=2 true 2>&1 | wc -c; echo done");
    let (stdout, stderr, _) = run_in(&dir, &script);
    assert!(stdout.trim_start().starts_with("1000") && stdout.ends_with("\ndone\n"));
    assert_eq!(stderr, "");

    let script = format!("x=${{y?{name}}} true 2>&1 | wc -c; echo done");
    assert!(run_in(&dir, &script).0.ends_with("\ndone\n"));
}

/// 前のコマンドが残した結果を、次の行で使える。
#[test]
fn waits_for_every_command() {
    let dir = temp_dir("pipeline_wait");
    write_script(&dir.join("late"), "#!/bin/sh\nsleep 0.2\necho late >f\n");
    assert_eq!(run_in(&dir, "./late | true\ncat f").0, "late\n");
}

/// シェルが順に開こうとすると、後ろのコマンドを始める前に止まってしまう。
#[test]
fn named_pipes_can_connect_commands_of_a_pipeline() {
    let dir = temp_dir("pipeline_fifo");
    let script = "mkfifo p q\n\
                  echo through >p | cat <p\n\
                  echo a | cat >q | cat <q\n\
                  echo loop >p | cat <p >q | cat <q\n\
                  cd . <p | cd . >p; echo done\n";
    let started = Instant::now();
    let (stdout, stderr, _) = run_in(&dir, script);
    assert_eq!((&*stdout, &*stderr), ("through\na\nloop\ndone\n", ""));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn commands_get_no_extra_descriptors() {
    let dir = temp_dir("pipeline_leaks");
    let expected = Command::new("ls").arg("/dev/fd").output().unwrap();
    let expected = stdout(&expected);
    for script in [
        "ls /dev/fd | cat",
        "true | ls /dev/fd | cat",
        "true | ls /dev/fd",
        "true | cd . | ls /dev/fd",
        // `fork` した子プロセスで行う場合。
        "true | ls /dev/fd 10>&- | cat",
        "echo a | cat 10>f | cat >g; ls /dev/fd",
    ] {
        assert_eq!(run_in(&dir, script).0, expected, "{script}");
    }
}

/// シェルは、次のコマンドのためのパイプを、10以上の番号で持っている。
#[test]
fn large_numbers_do_not_collide_with_pipes() {
    let dir = temp_dir("pipeline_large_numbers");
    for (script, out, err) in [
        ("echo a | cat 10>f 11>g 12>h | cat", "a\n", ""),
        ("echo a 10>&1 >f 1>&10 | cat", "a\n", ""),
        (
            "true | cat <&10 | true",
            "",
            "hermish: line 1: 10: Bad file descriptor\n",
        ),
    ] {
        let (stdout, stderr, _) = run_in(&dir, script);
        assert_eq!((&*stdout, &*stderr), (out, err), "{script}");
    }
}

/// 閉じている番号にパイプが割り当てられても、取り違えない。
#[test]
fn works_when_started_with_closed_descriptors() {
    let dir = temp_dir("pipeline_closed");
    let mut command = hermish();
    command.current_dir(&dir);
    // SAFETY: fork と exec の間で呼ぶのは、非同期シグナル安全な関数だけ。
    unsafe {
        command.pre_exec(|| {
            libc::close(libc::STDOUT_FILENO);
            libc::close(libc::STDERR_FILENO);
            Ok(())
        });
    }
    let script = "echo a | cat | cat >f\ncat <<E >g\nb\nE\necho c 2>h >&2 | cat\ncd . | cd .\n";
    let output = run(&mut command, script);
    assert_eq!(stderr(&output), "");
    for (file, text) in [("f", "a\n"), ("g", "b\n"), ("h", "c\n")] {
        assert_eq!(fs::read_to_string(dir.join(file)).unwrap(), text, "{file}");
    }
}
