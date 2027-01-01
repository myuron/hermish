//! 変数(XCU 2.5.3)と代入(XCU 2.9.1.2)の動きを、外から確かめる。

mod common;

use common::{hermish, run, run_in, stderr, stdout, temp_dir, write_script};

/// `script` の標準出力。エラーがなく、0で終わることも確かめる。
fn output_of(script: &str) -> String {
    let (stdout, stderr, status) = run_in(".".as_ref(), script);
    assert_eq!((&*stderr, status), ("", 0), "{script}");
    stdout
}

#[test]
fn assignments_before_a_command_reach_only_that_command() {
    for (script, expected) in [
        (
            "x=1 y=a\\ 'b c' sh -c 'echo \"$x\"; echo \"$y\"'",
            "1\na b c\n",
        ),
        ("x=1 x=2 printenv x; printenv x || echo unset", "2\nunset\n"),
        ("x= printenv x", "\n"),
        ("x=1 printenv x | cat", "1\n"),
        (">/dev/null x=1; printenv x || echo unset", "unset\n"),
    ] {
        assert_eq!(output_of(script), expected, "{script}");
    }

    let output = run(hermish().env("x", "0"), "x=1 printenv x\nprintenv x\n");
    assert_eq!(stdout(&output), "1\n0\n");
}

/// 環境変数だったものは、代入すると、コマンドに渡る値も変わる。
#[test]
fn assignments_alone_change_the_shell() {
    let script = "x=1 y=2\nprintenv x\nprintenv y || echo unset\nx=3 | cat\nprintenv x\n";
    let output = run(hermish().env("x", "0"), script);
    assert_eq!(stdout(&output), "1\nunset\n1\n");
    assert_eq!(stderr(&output), "");
}

#[test]
fn an_assignment_succeeds_unless_a_redirection_fails() {
    assert_eq!(run_in(".".as_ref(), "false; x=1").2, 0);
    assert_eq!(run_in(".".as_ref(), "x=1 </no/such/file").2, 1);
}

#[test]
fn an_assigned_path_is_searched() {
    let dir = temp_dir("assigned_path");
    write_script(&dir.join("tool"), "#!/bin/sh\necho found\n");
    let here = dir.display();
    for (script, expected) in [
        (format!("PATH={here} tool; tool"), ("found\n", 127)),
        (format!("PATH={here}; tool"), ("found\n", 0)),
    ] {
        let (stdout, _, status) = run_in(&dir, &script);
        assert_eq!((&*stdout, status), expected, "{script}");
    }
}

/// 普通の組み込みへの代入は残らず、組み込み自身が変えた変数は残る。
#[test]
fn assignments_before_cd_last_until_it_ends() {
    let script = "HOME=/usr cd; /bin/pwd; printenv HOME
                  OLDPWD=/ cd -; printenv PWD; printenv OLDPWD
                  PWD=x OLDPWD=y cd /usr; printenv PWD; printenv OLDPWD";
    let output = run(hermish().env("HOME", "/home"), script);
    assert_eq!(stdout(&output), "/usr\n/home\n/\n/\n/usr\n/usr\n/\n");
    assert_eq!(stderr(&output), "");
}
