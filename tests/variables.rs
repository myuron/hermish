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

#[test]
fn export_passes_variables_to_commands() {
    for (script, expected) in [
        ("x=1; export x; printenv x", "1\n"),
        ("export x; x=1; printenv x", "1\n"),
        (
            "export x=1 'y=a  b'; printenv x; printenv y; x=2; printenv x",
            "1\na  b\n2\n",
        ),
        ("x=1 export x; printenv x", "1\n"),
        (
            "export x=1; unset x; x=2; printenv x || echo unset",
            "unset\n",
        ),
        ("export x; printenv x || echo unset", "unset\n"),
        // 一度コマンドに渡したあとでも、変わる。
        (
            "export x=1; printenv x; unset x; printenv x || echo unset",
            "1\nunset\n",
        ),
        ("export -- x=1; printenv x", "1\n"),
        ("export x=1 | cat; printenv x || echo unset", "unset\n"),
    ] {
        assert_eq!(output_of(script), expected, "{script}");
    }
}

/// 出力は、読み直すと同じ状態になる形にする。
#[test]
fn attributes_are_listed_in_a_form_that_can_be_read_back() {
    let output = run(
        hermish().env_clear().current_dir("/"),
        "export b='it'\\''s' a=; export c; d=1; readonly d e; export -p; export; readonly -p; unset b a",
    );
    let exported = "export PWD=/\nexport a=''\nexport b='it'\\''s'\nexport c\n";
    assert_eq!(
        stdout(&output),
        format!("{exported}{exported}readonly d=1\nreadonly e\n")
    );
    assert_eq!(stderr(&output), "");
}

#[test]
fn unset_removes_variables() {
    for (script, expected) in [
        ("export x=1 y=2; unset x no_such; printenv y", "2\n"),
        (
            "export x=1; unset -v x; printenv x || echo unset",
            "unset\n",
        ),
        // 関数だけを消すので、変数は残る。
        ("export x=1; unset -f x; printenv x", "1\n"),
        ("unset PATH; printf found", "found"),
        ("unset", ""),
    ] {
        assert_eq!(output_of(script), expected, "{script}");
    }
}

/// 読み取り専用の変数への代入と、特殊組み込みの誤りでは、シェルが終わる(XCU 2.8.1)。
#[test]
fn errors_about_variables_end_the_shell() {
    let dir = temp_dir("variable_errors");
    for (script, message) in [
        ("readonly x=1; x=2", "x: is read-only"),
        ("readonly x; x=2 >f", "x: is read-only"),
        ("readonly x=1; x=2 echo a", "x: is read-only"),
        ("readonly x=1; x=2 cd /", "x: is read-only"),
        ("readonly x=1; x=2 export y", "x: is read-only"),
        ("readonly x=1; export x=2", "export: x: is read-only"),
        ("readonly x=1; readonly x=2", "readonly: x: is read-only"),
        ("readonly x=1; unset x", "unset: x: is read-only"),
        ("export 1x", "export: 1x: not a valid name"),
        ("readonly =a", "readonly: : not a valid name"),
        ("unset a=", "unset: a=: not a valid name"),
        ("export -a", "export: -a: unknown option"),
        ("export -p x", "export: -p: too many arguments"),
        ("unset -fv x", "unset: -f and -v cannot be used together"),
        ("export -p >&-", "export: write error: Bad file descriptor"),
    ] {
        let (stdout, stderr, status) = run_in(&dir, &format!("{script}; echo next\necho next"));
        assert_eq!(stderr, format!("hermish: line 1: {message}\n"), "{script}");
        assert_eq!((&*stdout, status), ("", 2), "{script}");

        // パイプラインの中では、そのコマンドが終わるだけ。
        let script = script.rsplit_once("; ").map_or(script, |(_, last)| last);
        let script = format!("readonly x=1\n{script} | cat; true | {script} || echo next");
        let (stdout, _, status) = run_in(&dir, &script);
        assert_eq!((&*stdout, status), ("next\n", 0), "{script}");
    }
}

/// 途中で失敗した一時的な代入も、残らない。
#[test]
fn a_failed_temporary_assignment_leaves_nothing() {
    let script = "export a=1; readonly r; true | a=2 r=3 true; printenv a";
    assert_eq!(run_in(".".as_ref(), script).0, "1\n");
}

/// 普通のコマンドの誤りは、シェルを終わらせない。
#[test]
fn cd_reports_a_read_only_pwd() {
    let script = "readonly OLDPWD; cd /usr; printenv PWD; /bin/pwd";
    let (stdout, stderr, _) = run_in("/".as_ref(), script);
    assert_eq!(stdout, "/usr\n/usr\n");
    assert_eq!(stderr, "hermish: line 1: cd: OLDPWD: is read-only\n");
}
