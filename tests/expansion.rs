//! 語の展開(XCU 2.6)を、外から確かめる。

mod common;

use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

use common::{hermish, run, run_in, stderr, stdout, temp_dir, write_script};

/// `script` を、引数を `<...>` で囲んで出す `p` を使えるようにして実行する。
///
/// 標準出力を返す。エラーがなく、0で終わることも確かめる。
fn output_of(script: &str) -> String {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    let dir = DIR.get_or_init(|| {
        let dir = temp_dir("expansion");
        let p = "#!/bin/sh\nfor i do printf '<%s>' \"$i\"; done; echo\n";
        write_script(&dir.join("p"), p);
        dir
    });
    let path = format!("{}:/usr/bin:/bin", dir.display());
    // 文字の数え方が、テストを動かす環境で変わらないようにする。
    let output = run(hermish().env("PATH", path).env("LC_ALL", "C"), script);
    assert_eq!(stderr(&output), "", "{script}");
    assert_eq!(output.status.code(), Some(0), "{script}");
    stdout(&output).into()
}

#[track_caller]
fn check(cases: &[(&str, &str)]) {
    for (script, expected) in cases {
        assert_eq!(output_of(script), *expected, "{script}");
    }
}

#[test]
fn variables_are_replaced_by_their_values() {
    check(&[
        (
            "x=1; p $x ${x} a$x-${x}b '$x' \\$x \"$x\"",
            "<1><1><a1-1b><$x><$x><1>\n",
        ),
        ("p \"$no_such\" a${no_such}b", "<><ab>\n"),
        ("x=1 y=$x; p $y; x=2 y=$x; p $y", "<1>\n<2>\n"),
        ("x=1; x=2 p $x; p $x", "<1>\n<1>\n"),
        ("x=p; $x a", "<a>\n"),
        ("x='a  b' y=$x z=\"$x\"; p \"$y\" \"$z\"", "<a  b><a  b>\n"),
        ("x='$y'; p $x", "<$y>\n"),
    ]);
}

/// `$@` と `$*`(XCU 2.5.2)。
#[test]
fn positional_parameters_are_expanded() {
    check(&[
        (
            "set a 'b  c' d; p $# \"$1\" \"$2\" $3$4 ${3}",
            "<3><a><b  c><d><d>\n",
        ),
        (
            "set 1 2 3 4 5 6 7 8 9 x; p $10 ${10} ${010}",
            "<10><x><x>\n",
        ),
        (
            "set a 'b c'; p \"$@\" $@; p \"$*\" $*",
            "<a><b c><a><b><c>\n<a b c><a><b><c>\n",
        ),
        // 前後の文字列は、最初と最後につながる。
        (
            "set a 'b c'; p \"x$@y\" x$@y \"$@$@\"",
            "<xa><b cy><xa><b><cy><a><b ca><b c>\n",
        ),
        (
            "set '' ''; p \"$@\" x$@y; p $@; p \"$*\"",
            "<><><x><y>\n\n< >\n",
        ),
        (
            "p \"$@\" $@ $*; p \"$@\"'' \"$*\"; p x\"$@\"y",
            "\n<><>\n<xy>\n",
        ),
        (
            "IFS=-+; set a 'b c'; p \"$*\" $*; x=$*; p \"$x\"",
            "<a-b c><a><b c>\n<a-b c>\n",
        ),
        (
            "IFS=; set a 'b c'; p \"$*\" $* \"$@\"",
            "<ab c><a><b c><a><b c>\n",
        ),
        (
            "unset IFS; set a b; p \"$*\"; IFS=' :'; set 'a ' ':b'; p $@",
            "<a b>\n<a><><b>\n",
        ),
        ("LC_ALL=C.UTF-8 IFS=、。; set a b; p \"$*\"", "<a、b>\n"),
        // 区切れない場所の `$@` は、IFS ではなく空白でつなぐ。
        ("IFS=:; set a b; x=$@; p \"$x\"", "<a b>\n"),
        (
            "set a 'b  c'; x=$@ y=\"$@\"; p \"$x\" \"$y\"; cat <<E\n$@\nE",
            "<a b  c><a b  c>\na b  c\n",
        ),
    ]);
}

#[test]
fn set_and_shift_change_the_positional_parameters() {
    check(&[
        (
            "set a b c; shift; p $@; shift 2; p $#; shift 0",
            "<b><c>\n<0>\n",
        ),
        (
            "set -- -a b; p $@; set x; p $@; set --; p $#",
            "<-a><b>\n<x>\n<0>\n",
        ),
        ("set a b; set -- \"$2\" \"$1\"; p $@", "<b><a>\n"),
        ("set a; set b | shift; p $@", "<a>\n"),
        ("false; : $x ignored; p $?", "<0>\n"),
    ]);
    let (stdout, stderr, _) = run_in(".".as_ref(), "set a; shift 2; echo $? $1; shift x; echo no");
    assert_eq!(stdout, "1 a\n");
    assert_eq!(
        stderr,
        "hermish: line 1: shift: not enough positional parameters\n\
         hermish: line 1: shift: x: not a valid number\n"
    );
}

/// 読み直せる形で、名前の順に出す。
#[test]
fn set_lists_the_variables() {
    let output = run(
        hermish().env_clear().env("PPID", "0").current_dir("/"),
        "b='a  b' PPID=1; export c; set; x='it'\\''s' set | tail -n 1",
    );
    assert_eq!(stderr(&output), "");
    assert_eq!(
        stdout(&output),
        "IFS=' \t\n'\nPPID=1\nPWD=/\nb='a  b'\nx='it'\\''s'\n"
    );
}

/// `${x-word}` などの、8つの形(XCU 2.6.2 の表)。
#[test]
fn substitutions_depend_on_whether_the_parameter_is_set() {
    check(&[
        (
            "x=1 e=; p \"${x-w}\" \"${e-w}\" \"${n-w}\" \"${x:-w}\" \"${e:-w}\" \"${n:-w}\"",
            "<1><><w><1><w><w>\n",
        ),
        (
            "x=1 e=; p \"${x+w}\" \"${e+w}\" \"${n+w}\" \"${x:+w}\" \"${e:+w}\" \"${n:+w}\"",
            "<w><w><><w><><>\n",
        ),
        (
            "x=1 e=; p \"${x=w}\" \"${e=w}\" \"${n=w}\"; p \"$x\" \"$e\" \"$n\"",
            "<1><><w>\n<1><><w>\n",
        ),
        (
            "x=1 e=; p \"${x:=w}\" \"${e:=w}\" \"${n:=w}\"; p \"$x\" \"$e\" \"$n\"",
            "<1><w><w>\n<1><w><w>\n",
        ),
        ("x=1 e=; p \"${x?w}\" \"${e?w}\" \"${x:?w}\"", "<1><><1>\n"),
        // 使わない語は、展開しない。
        (
            "x=1; p ${x-${y=2}} ${z+${y=2}} \"$y\" ${x-${a!}}",
            "<1><><1>\n",
        ),
        ("x=1; p ${n-${x+$x$x}}", "<11>\n"),
        ("set a; p ${1-w} ${2-w} ${#-w} ${?:+w}", "<a><w><1><w>\n"),
    ]);
}

/// 代わりの語も、引用符の外では単語分割をする。
#[test]
fn substituted_words_are_split_unless_quoted() {
    check(&[
        (
            "p ${n-a  'b  c' d\"e  f\"} \"${n-a  'b'}\"",
            "<a><b  c><de  f><a  'b'>\n",
        ),
        ("IFS=b; p ${n-abc} x${n-b}y", "<a><c><x><y>\n"),
        (
            "p ${n=a  b} \"$n\"; y=${m-a  b}; p \"$y\"",
            "<a><b><a  b>\n<a  b>\n",
        ),
        ("p ${n-} ${n-''} \"${n-}\" \"${n+a}\"", "<><><>\n"),
        (
            "set a 'b c'; p ${1+\"$@\"} \"${1+x$@}\" ${1+$@}",
            "<a><b c><xa><b c><a><b><c>\n",
        ),
        (
            "p ${1+\"$@\"} ${@-none} \"${@:-none}\"; set ''; p \"${@-none}\" \"${*:-none}\"",
            "<none><none>\n<><none>\n",
        ),
        (
            "set '' ''; p \"${@:-w}\" \"${*:-w}\"; IFS=; p \"${@:-w}\" \"${*:-w}\"",
            "<><>< >\n<><><w>\n",
        ),
        ("cat <<E\n${n-a \"b\" 'c'} ${n+x}.\nE", "a b 'c' .\n"),
    ]);
}

/// `${x%word}` などの4つ。パターンの細かい規則は `src/pattern.rs` で確かめている。
#[test]
fn patterns_remove_a_prefix_or_a_suffix() {
    check(&[
        (
            "x=a/b.c.d; p ${x#*/} ${x##*.} ${x%.*} ${x%%.*} ${x#z} \"${n#a}\" ${x%}",
            "<b.c.d><d><a/b.c><a/b><a/b.c.d><><a/b.c.d>\n",
        ),
        // 全体を囲む引用符は、パターンには効かない(XCU 2.6.2)。
        (
            "x='a*b'; p \"${x#*}\" \"${x#\"*\"}\" \"${x#a\\*}\" ${x%\"*b\"}",
            "<a*b><a*b><b><a>\n",
        ),
        // 展開した値は、引用しなければパターンになる。
        (
            "x='a*b' y='*'; p \"${x%$y}\" \"${x%%$y}\" \"${x#a\"$y\"}\"; y='\\*b'; p \"${x%$y}\"",
            "<a*b><><b>\n<a>\n",
        ),
        (
            "x='a b  c'; p ${x#a} \"${x#a}\"; IFS=:; x=a:b:c; p ${x#a}",
            "<b><c>< b  c>\n<><b><c>\n",
        ),
        (
            "set a.b c.d; p ${1%.*} \"${@%.*}\" \"${*#*.}\"; x=日本; p ${x%?} | od -An -tx1 | tr -d ' \\n'",
            "<a><a><c><b d>\n3ce697a5e69c3e0a",
        ),
        ("LC_ALL=C.UTF-8; x=日本; p ${x%?} ${x#日}", "<日><本>\n"),
        (
            "x=ab; p ${x%${n=b}} $n; p ${x#${m=a}} | cat; p \"$m\"",
            "<a><b>\n<b>\n<>\n",
        ),
    ]);
}

#[test]
fn a_tilde_is_a_home_directory() {
    let dir = temp_dir("tilde");
    for (script, expected) in [
        (
            "HOME='/a  *'; p ~ ~/b ~b/~ '~' \\~ \"~\" a~ ~\"b\"",
            "</a  *></a  */b><~b/~><~><~><~><a~><~b>\n",
        ),
        (
            "HOME=/a; x=~:~/b:c~:\"~\"; p $x; p a=~ ${n-~} ${n-a~} \"${n-~}\"",
            "</a:/a/b:c~:~>\n<a=~></a><a~><~>\n",
        ),
        (
            "HOME=/a/; p ~ ~/b; HOME=/; p ~ ~/b ~/; HOME=; p ~ ~/b",
            "</a/></a/b>\n</></b></>\n<></b>\n",
        ),
        (
            "unset HOME; p ~ ~/a ~no-such-user/a",
            "<~><~/a><~no-such-user/a>\n",
        ),
        (
            "x='~'; p $x; HOME=/a; p ${n=~} $n; x=/a/b; p ${x#~}",
            "<~>\n</a></a>\n</b>\n",
        ),
        ("HOME=/a; cat <<E\n~ ${n-~}\nE", "~ ~\n"),
        (
            "HOME=/a; export x=${n-~:~/b}:~; p \"$x\"; x=${n-b:~}; p \"$x\"",
            "</a:/a/b:/a>\n<b:/a>\n",
        ),
    ] {
        assert_eq!(output_of(script), expected, "{script}");
    }
    // どのシステムにもある利用者。場所はシステムによって違う。
    let root = if cfg!(target_os = "macos") {
        "/var/root"
    } else {
        "/root"
    };
    assert_eq!(
        output_of("p ~root ~root/a"),
        format!("<{root}><{root}/a>\n")
    );

    fs::create_dir(dir.join("sub")).unwrap();
    let script = "HOME=$PWD/sub; echo a >~/f; cat sub/f";
    assert_eq!(run_in(&dir, script), ("a\n".into(), "".into(), 0));
}

/// `export` と `readonly` の引数は、代入と同じように展開する(XCU 2.9.1.1)。
#[test]
fn arguments_of_declaration_utilities_are_expanded_as_assignments() {
    check(&[
        (
            "v='a  b' HOME=/h; export x=$v:~ y=\"$v\"c; printenv x; printenv y",
            "a  b:/h\na  bc\n",
        ),
        (
            "HOME=/h; 'ex'port x=~ y=z~:~/a; p \"$x\" \"$y\"",
            "</h><z~:/h/a>\n",
        ),
        (
            "v='a  b*'; readonly x=$v y=*; p \"$x\" \"$y\"",
            "<a  b*><*>\n",
        ),
        (
            "v='x y'; export $v; x=1 y=2; printenv x; printenv y",
            "1\n2\n",
        ),
        // ほかのコマンドの引数は、普通に展開する。
        ("v='a b' HOME=/h; p x=$v x=~", "<x=a><b><x=~>\n"),
    ]);
}

#[test]
fn length_counts_characters() {
    check(&[
        (
            "x=abc; p ${#x} ${#n} \"${#x}\" ${#}; set a bb; p ${#2} ${#@} ${#*} $#",
            "<3><0><3><0>\n<2><2><2><2>\n",
        ),
        (
            "LC_ALL=C.UTF-8; x=日本語; p ${#x}; LC_ALL=C; p ${#x}",
            "<3>\n<9>\n",
        ),
    ]);
}

/// 展開の中の代入は残る。パイプラインの中では、シェルに残らない(XCU 2.13)。
#[test]
fn assignments_in_expansions_stay_in_their_environment() {
    check(&[
        (": ${n=1}; p $n", "<1>\n"),
        ("p ${n=1} >${m=/dev/null}; p $n $m", "<1></dev/null>\n"),
        ("x=${n=1} p; p $n", "\n<1>\n"),
        (
            "p ${n=1} $n | cat; : | p ${n=2} | cat; p \"$n\"",
            "<1><1>\n<2>\n<>\n",
        ),
        (
            "p a >${n=/dev/null} | cat; x=${n=1} p | cat; p \"$n\"",
            "\n<>\n",
        ),
        (
            "p \"a${n=1}\" ${m-\"${n=1}\"} | cat; p \"$n\"",
            "<a1><1>\n<>\n",
        ),
        ("cat <<E | cat; p \"$n\"\n${n=1}\nE", "1\n<>\n"),
        ("cat <<E; p \"$n\"\n${n=1}\nE", "1\n<1>\n"),
        // 一時的な代入をしている変数でも、シェルの変数を変える。
        ("n= x=${n:=1} sh -c 'echo $n$x'; p $n", "11\n<1>\n"),
    ]);
}

/// 単語分割(XCU 2.6.5)。細かい規則は `src/split.rs` で確かめている。
#[test]
fn unquoted_values_are_split() {
    check(&[
        (
            "x=' a  b '; p $x; p x$x\"$x\"y",
            "<a><b>\n<x><a><b>< a  b y>\n",
        ),
        ("x='  '; p a $x b$no_such; p $x; p $no_such", "<a><b>\n\n\n"),
        ("IFS=:; x='a b:c'; p $x; p \"$x\"", "<a b><c>\n<a b:c>\n"),
        ("x='a b'; IFS=; p $x; unset IFS; p $x", "<a b>\n<a><b>\n"),
        // 書いたままの文字列は、区切らない。
        ("IFS=b; p abc", "<abc>\n"),
        // コマンド名も区切る。空になれば、次の語がコマンド名になる。
        ("x='p a'; $x b; $no_such p c", "<a><b>\n<c>\n"),
        ("false; $no_such; p $?", "<0>\n"),
    ]);
    // コマンド名がなくなれば、代入はシェルに残る。
    check(&[("x=1; x=2 $no_such; p $x", "<2>\n")]);
}

/// 受け継いだ IFS は使わない(XCU 2.5.3)。
#[test]
fn ifs_starts_with_the_default_value() {
    let output = run(hermish().env("IFS", "1"), "x='a b1c'; printf '<%s>' $x");
    assert_eq!(stdout(&output), "<a><b1c>");
}

#[test]
fn special_parameters_describe_the_shell() {
    check(&[
        ("false; p $? $?; p $?", "<1><1>\n<0>\n"),
        (
            "p \"$-\" \"$!\"; x=$$; p | p; sh -c 'test $PPID = '$x && p ok",
            "<><>\n\n<ok>\n",
        ),
        (
            "p $LINENO\n\np $LINENO; LINENO=9; p $LINENO",
            "<1>\n<3>\n<9>\n",
        ),
    ]);
    let output = run(hermish().env("LINENO", "9"), "echo $LINENO\n");
    assert_eq!(stdout(&output), "1\n");
    let output = run(&mut hermish(), "echo $0 $PPID\n");
    let parent = std::process::id();
    let name = env!("CARGO_BIN_EXE_hermish");
    assert_eq!(stdout(&output), format!("{name} {parent}\n"));
}

#[test]
fn redirections_and_here_documents_are_expanded() {
    let dir = temp_dir("expanded_redirections");
    for (script, out) in [
        // リダイレクト先は、区切らない。
        ("x='a b'; echo 1 >$x; cat 'a b'", "1\n"),
        ("x=f; echo 2 >$x; x=g cat <$x", "2\n"),
        ("x=1; echo 3 2>&$x", "3\n"),
        ("x=-; cat <&$x 2>f || echo closed", "closed\n"),
        (
            "x='a  b'; cat <<E\n$x \"$x\" '$x' \\$x\nE",
            "a  b \"a  b\" 'a  b' $x\n",
        ),
        ("x=1; cat <<'E'\n$x\nE", "$x\n"),
        // 前に書いた代入は、リダイレクトには効かない。
        ("x=a; x=b cat <<E\n$x\nE", "a\n"),
    ] {
        assert_eq!(run_in(&dir, script), (out.into(), "".into(), 0), "{script}");
    }
    for (script, message) in [
        ("x=f; echo >&$x; echo next", "f: not a file descriptor"),
        ("echo >&$x; echo next", ": not a file descriptor"),
        ("echo >$x; echo next", ": No such file or directory"),
    ] {
        let (stdout, stderr, _) = run_in(&dir, script);
        assert_eq!(stdout, "next\n", "{script}");
        assert_eq!(stderr, format!("hermish: line 1: {message}\n"), "{script}");
    }
}

/// 展開の誤りでは、コマンドを実行せず、対話でないシェルは終わる(XCU 2.8.1)。
#[test]
fn an_expansion_error_ends_the_shell() {
    let dir = temp_dir("expansion_errors");
    for (script, message) in [
        ("rm keep ${x!}", "${x!}: bad substitution"),
        ("rm keep >${x!}", "${x!}: bad substitution"),
        ("x=${x!} rm keep", "${x!}: bad substitution"),
        ("x=${x!}", "${x!}: bad substitution"),
        ("cat <<E\n${x!}\nE", "${x!}: bad substitution"),
        ("rm keep ${n?}", "n: parameter not set"),
        ("n=; rm keep ${n:?}", "n: parameter not set or empty"),
        ("m=1; rm keep ${n?a  '$m' $m}", "n: a  $m 1"),
        ("rm keep ${1=a}", "1: cannot be assigned"),
        ("rm keep ${@=a}", "@: cannot be assigned"),
        ("readonly n; rm keep ${n=1}", "n: is read-only"),
        // 展開したあとで、まだできないことがわかるもの。
        (
            "x='k*'; rm $x",
            "pathname expansion is not supported yet: `k*`",
        ),
        (
            "x='k?'; rm -f ./$x",
            "pathname expansion is not supported yet: `./k?`",
        ),
        (
            "x=a]; rm [$x",
            "pathname expansion is not supported yet: `[a]`",
        ),
        ("x=eval; $x rm keep", "eval: not supported yet"),
    ] {
        fs::write(dir.join("keep"), "").unwrap();
        let (stdout, stderr, status) = run_in(&dir, &format!("{script}\necho next"));
        assert_eq!(stderr, format!("hermish: line 1: {message}\n"), "{script}");
        assert_eq!((&*stdout, status), ("", 2), "{script}");
        assert!(dir.join("keep").exists(), "ran rm: {script}");
    }
    // パイプラインの中では、そのコマンドが終わるだけ。
    for bad in ["${x!}", "${x?}", "${1=a}"] {
        let script = format!("echo {bad} | cat; cat | echo {bad} || echo next");
        let (stdout, _, status) = run_in(&dir, &script);
        assert_eq!((&*stdout, status), ("next\n", 0), "{script}");
    }
}

/// 引用した値や、区切らない場所では、`*` はただの文字。
#[test]
fn patterns_in_values_are_plain_text_where_files_are_not_searched() {
    let dir = temp_dir("plain_patterns");
    let script = "x='*' y=$x; echo \"$x$y\" >$x; cat '*'; test '[' = \"[\"";
    assert_eq!(run_in(&dir, script), ("**\n".into(), "".into(), 0));
}
