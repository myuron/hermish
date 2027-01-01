//! リダイレクト(XCU 2.7)の動きを、外から確かめる。

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::process::Command;

use common::{hermish, run, run_in, stderr, stdout, temp_dir, write_script};

#[test]
fn opens_files_for_commands() {
    let dir = temp_dir("redirect_files");
    for (script, file) in [
        ("echo a >f", "a\n"),
        ("echo b >|f", "b\n"),
        ("echo c >>f; echo d >>f", "b\nc\nd\n"),
        // `<>` は、読み書きのどちらもでき、元の中身を消さない。
        ("echo B 1<>f; cat <>f >g; cat <g >f", "B\nc\nd\n"),
        ("echo e <>new >f; cat new >>f", "e\n"),
        (">f", ""),
        // リダイレクトは、コマンド名の前にも書ける。
        (">f echo g", "g\n"),
        // 左から順に行うので、最後のものが残る。途中のファイルも作られる。
        ("echo h >f2 >f; cat f2 >>f", "h\n"),
        // `*` は展開しない。
        ("echo i >'*' ; cat <* >f", "i\n"),
    ] {
        assert_eq!(run_in(&dir, script), ("".into(), "".into(), 0), "{script}");
        assert_eq!(fs::read_to_string(dir.join("f")).unwrap(), file, "{script}");
    }
}

/// 新しいファイルの権限は 0666 で、umask の分だけ減る(XCU 1.1.1.4)。
#[test]
fn the_umask_decides_the_mode_of_new_files() {
    let dir = temp_dir("redirect_umask");
    let mut command = hermish();
    command.current_dir(&dir);
    // SAFETY: fork と exec の間で呼ぶのは、非同期シグナル安全な関数だけ。
    unsafe {
        command.pre_exec(|| {
            libc::umask(0o027);
            Ok(())
        });
    }
    run(&mut command, ">a >>b >|c <>d\n");
    for name in ["a", "b", "c", "d"] {
        let mode = fs::metadata(dir.join(name)).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o640, "{name}");
    }
}

#[test]
fn copies_and_closes_descriptors_from_left_to_right() {
    let dir = temp_dir("redirect_copies");
    write_script(&dir.join("both"), "#!/bin/sh\necho out\necho err >&2\n");
    for (script, out, err) in [
        ("./both", "out\n", "err\n"),
        ("./both 2>&1", "out\nerr\n", ""),
        ("./both >&2", "", "out\nerr\n"),
        ("./both >f 2>&1", "", ""),
        ("./both 2>&1 >f", "err\n", ""),
        // 入れ替える。
        ("./both 3>&1 1>&2 2>&3 3>&-", "err\n", "out\n"),
        ("echo a >f; cat 5<f <&5", "a\n", ""),
        (
            "echo a >f; cat <&5 5<f",
            "",
            "hermish: line 1: 5: Bad file descriptor\n",
        ),
        // 閉じているものを閉じても、エラーにならない。
        ("echo a 7>&-", "a\n", ""),
        ("echo a 1>&1 2>&2", "a\n", ""),
    ] {
        let (stdout, stderr, _) = run_in(&dir, script);
        assert_eq!((&*stdout, &*stderr), (out, err), "{script}");
    }
}

#[test]
fn builtins_are_redirected_and_the_shell_is_restored() {
    let dir = temp_dir("redirect_builtin");
    let here = dir.display();
    fs::create_dir(dir.join("sub")).unwrap();
    let script = "cd sub\ncd - >f 2>&-\necho still here\ncat sub/f\n\
                  cd /no/such/dir 2>err\necho status >&2\ncat err\n";
    assert_eq!(
        run_in(&dir, script),
        (
            format!(
                "still here\n{here}\n\
                 hermish: line 5: cd: /no/such/dir: No such file or directory\n"
            ),
            "status\n".into(),
            0
        )
    );
}

#[test]
fn a_failed_redirection_runs_nothing() {
    let dir = temp_dir("redirect_failure");
    for (script, message, status) in [
        ("echo a <none", "none: No such file or directory", 1),
        ("echo a >no/dir", "no/dir: No such file or directory", 1),
        (">.", ".: Is a directory", 1),
        ("echo a >''", ": No such file or directory", 1),
        ("echo a >&9", "9: Bad file descriptor", 1),
        ("echo a <&99999999999", "2147483647: Bad file descriptor", 1),
        ("echo a 99999999999>f", "2147483647: Bad file descriptor", 1),
        ("cd / <none", "none: No such file or directory", 1),
        // 失敗する前に作ったファイルは残り、あとのものは作られない。
        (
            "echo a >made <none >unmade",
            "none: No such file or directory",
            1,
        ),
    ] {
        let (stdout, stderr, code) = run_in(&dir, script);
        assert_eq!(stdout, "", "{script}");
        assert_eq!(stderr, format!("hermish: line 1: {message}\n"), "{script}");
        assert_eq!(code, status, "{script}");

        // 次のコマンドへ進み、標準入出力は元に戻っている。
        let (stdout, _, code) = run_in(&dir, &format!("{script}; /bin/pwd\n"));
        assert_eq!(stdout, format!("{}\n", dir.display()), "{script}");
        assert_eq!(code, 0, "{script}");
    }
    assert!(dir.join("made").exists());
    assert!(!dir.join("unmade").exists());
}

/// 特殊組み込みのリダイレクトに失敗したら、対話でないシェルは終わる(XCU 2.8.1)。
#[test]
fn a_failed_redirection_of_a_special_builtin_ends_the_shell() {
    let dir = temp_dir("redirect_special");
    let (stdout, stderr, status) = run_in(&dir, "exit 0 <none; echo a\necho b\n");
    assert_eq!(stdout, "");
    assert_eq!(stderr, "hermish: line 1: none: No such file or directory\n");
    assert_eq!(status, 1);
}

/// エラーは、そこまでに変えた標準エラーに出す。dash と bash も同じ。
#[test]
fn errors_go_to_the_redirected_standard_error() {
    let dir = temp_dir("redirect_errors");
    for script in [
        "no-such-command 2>f",
        "cat 2>f <none",
        "./. 2>f",
        "cd /no 2>f",
    ] {
        let (_, stderr, _) = run_in(&dir, script);
        assert_eq!(stderr, "", "{script}");
        let file = fs::read_to_string(dir.join("f")).unwrap();
        assert!(file.starts_with("hermish: line 1: "), "{script}: {file}");
    }
}

/// シェルは、元のファイルの控えに10以上の番号を使う。利用者から見えてはならない。
#[test]
fn large_numbers_do_not_collide_with_the_shell() {
    let dir = temp_dir("redirect_large");
    for (script, out, err) in [
        ("cd / 1>f 10>g 11>h; echo a", "a\n", ""),
        ("cd / 1>f 10>&- 2>h; echo a; echo b >&2", "a\n", "b\n"),
        ("echo a 10>f 11>&10 1>&11; cat f", "a\n", ""),
        // 閉じてあった番号を、もう一度使う。
        ("echo a 10>&- >f 10>g; echo b", "b\n", ""),
        ("echo a 10>&- >f 10>&-; echo b", "b\n", ""),
        ("echo a >f 11>&- 10>g; echo b", "b\n", ""),
        ("cd . 10>f 10>&- >g 10>h; echo b", "b\n", ""),
        ("cd . 10>&- 2>f 10>g; echo b >&2", "", "b\n"),
        ("cat 10<&- </dev/null 10</dev/null\necho b", "b\n", ""),
        (
            "echo a >f 2>&10; echo b",
            "b\n",
            "hermish: line 1: 10: Bad file descriptor\n",
        ),
    ] {
        let (stdout, stderr, _) = run_in(&dir, script);
        assert_eq!((&*stdout, &*stderr), (out, err), "{script}");
    }
}

#[test]
fn here_documents_become_the_input() {
    let dir = temp_dir("here_documents");
    for (script, out) in [
        ("cat <<E\na  $'\\$b'\nE\necho next", "a  $'$b'\nnext\n"),
        ("cat <<'E'\n$a `b` \\\nE", "$a `b` \\\n"),
        ("cat <<-E\n\ta\n\tE", "a\n"),
        ("cat <<E\nE", ""),
        ("cat <<A - 3<<B <&3\n1\nA\n2\nB", "2\n"),
        ("cat <<A; cat <<B\n1\nA\n2\nB", "1\n2\n"),
        ("cat <<E >f && cat f f\na\nE", "a\na\n"),
        // コマンドがなくても、本文をコマンドとして読んだりしない。
        ("<<E\necho a\nE\necho b", "b\n"),
        ("cd . <<E; echo c\necho a\nE", "c\n"),
    ] {
        assert_eq!(run_in(&dir, script), (out.into(), "".into(), 0), "{script}");
    }
}

/// パイプの容量を超えても止まらず、読まれなくても困らない。
#[test]
fn here_documents_can_be_large() {
    let dir = temp_dir("here_documents_large");
    let tmp = dir.join("tmp");
    fs::create_dir(&tmp).unwrap();
    for size in [4096, 65536, 65537, 1_000_000] {
        let body = "x".repeat(size - 1);
        let script = format!("cat <<E >f\n{body}\nE\ntrue <<E\n{body}\nE\n");
        for tmpdir in [&tmp, &dir.join("missing")] {
            let output = run(hermish().current_dir(&dir).env("TMPDIR", tmpdir), &script);
            assert_eq!(stderr(&output), "", "{size}");
            assert_eq!(output.status.code(), Some(0), "{size}");
            let copy = fs::read_to_string(dir.join("f")).unwrap();
            assert!(copy.len() == size && copy.trim_end() == body, "{size}");
        }
    }
    // 一時ファイルを残さない。
    assert_eq!(fs::read_dir(&tmp).unwrap().count(), 0);
}

/// 本文の一時ファイルをシェルが書けなくても、失敗するのは、そのコマンドだけ。
#[test]
fn a_here_document_that_cannot_be_stored_is_an_error() {
    let dir = temp_dir("here_documents_limit");
    let script = format!("cat <<E\n{}\nE\necho next\n", "a".repeat(100_000));
    let mut command = hermish();
    command.current_dir(&dir);
    // SAFETY: fork と exec の間で呼ぶのは、非同期シグナル安全な関数だけ。
    unsafe {
        command.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: 1024,
                rlim_max: 1024,
            };
            libc::setrlimit(libc::RLIMIT_FSIZE, &limit);
            Ok(())
        });
    }
    let output = run(&mut command, &script);
    assert_eq!(stdout(&output), "next\n");
    assert_eq!(
        stderr(&output),
        "hermish: line 1: here-document: File too large\n"
    );
}

#[test]
fn here_documents_do_not_depend_on_the_umask() {
    let dir = temp_dir("here_documents_umask");
    let body = "a".repeat(100_000);
    let mut command = hermish();
    command.current_dir(&dir);
    // SAFETY: fork と exec の間で呼ぶのは、非同期シグナル安全な関数だけ。
    unsafe {
        command.pre_exec(|| {
            libc::umask(0o777);
            Ok(())
        });
    }
    let output = run(&mut command, &format!("cat <<E\n{body}\nE\n"));
    assert_eq!(stderr(&output), "");
    assert_eq!(stdout(&output).trim_end(), body);
}

/// 開いたままのファイル記述子が残ると、パイプの相手が入力の終わりに気づけない。
#[test]
fn commands_get_no_extra_descriptors() {
    let dir = temp_dir("redirect_leaks");
    let expected = Command::new("ls").arg("/dev/fd").output().unwrap();
    let expected = stdout(&expected);
    let list = "ls /dev/fd";
    for script in [
        list.to_owned(),
        format!("{list} 2>f <f"),
        format!("echo a >f 5>g; cd . >f 3<f; cat <none; {list}"),
        format!("{list} 9>&-"),
        format!("{list} <<E\na\nE\n"),
        format!("{list} <<E\n{}\nE\n", "a".repeat(100_000)),
    ] {
        assert_eq!(run_in(&dir, &script).0, expected, "{script}");
    }
}
