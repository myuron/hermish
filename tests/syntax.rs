//! パーサを、ライブラリとして外から確かめる。

#[path = "syntax/render.rs"]
mod render;

use std::io;
use std::time::{Duration, Instant};

use hermish::syntax::ast::{CommandKind, List, RedirectTarget};
use hermish::syntax::{Error, ErrorKind, Parser, Source, Span};
use render::render;

const VALID: &str = include_str!("syntax/valid.txt");
const INVALID: &str = include_str!("syntax/invalid.txt");
const INCOMPLETE: &str = include_str!("syntax/incomplete.txt");

/// 一覧のファイルから、入力を1件ずつ取り出す。
fn cases(file: &str) -> impl Iterator<Item = String> {
    file.lines()
        .filter(|line| !line.is_empty() && !line.starts_with("## "))
        .map(|line| line.replace('⏎', "\n") + "\n")
}

fn parse_all(mut parser: Parser) -> Result<Vec<List>, Error> {
    let mut lists = Vec::new();
    while let Some(list) = parser.next_command()? {
        lists.push(list);
    }
    Ok(lists)
}

fn parse(text: &str) -> Result<Vec<List>, Error> {
    parse_all(Parser::new(text))
}

/// 構文木を、短い文字列にしたもの。
fn tree(text: &str) -> String {
    let lists = parse(text).unwrap_or_else(|err| panic!("{text:?}: {err}"));
    let lists: Vec<String> = lists
        .iter()
        .filter(|list| !list.items.is_empty())
        .map(render)
        .collect();
    lists.join("\n")
}

/// 1行ずつ渡し、何行渡したかを数える。
struct Lines<'a> {
    rest: &'a [u8],
    read: usize,
    continued: Vec<bool>,
}

impl<'a> Lines<'a> {
    fn new(text: &'a str) -> Self {
        Lines {
            rest: text.as_bytes(),
            read: 0,
            continued: Vec::new(),
        }
    }
}

impl Source for Lines<'_> {
    fn read_line(&mut self, text: &mut Vec<u8>, continued: bool) -> io::Result<bool> {
        let Some(line) = self.rest.split_inclusive(|&byte| byte == b'\n').next() else {
            return Ok(false);
        };
        text.extend_from_slice(line);
        self.rest = &self.rest[line.len()..];
        self.read += 1;
        self.continued.push(continued);
        Ok(true)
    }
}

#[test]
fn accepts_valid_input() {
    for text in cases(VALID) {
        if let Err(err) = parse(&text) {
            panic!("{text:?}: {err}");
        }
    }
}

#[test]
fn rejects_invalid_input() {
    for text in cases(INVALID) {
        let err = parse(&text).expect_err(&text);
        assert!(
            matches!(err.kind, ErrorKind::Syntax(_)),
            "{text:?}: {err:?}"
        );
    }
}

#[test]
fn tells_incomplete_input_from_invalid_input() {
    for text in cases(INCOMPLETE) {
        let err = parse(&text).expect_err(&text);
        assert!(err.is_incomplete(), "{text:?}: {err:?}");
    }
}

/// 正しい入力を途中の行で切ると、正しいか、続きが要るかのどちらかになる。
#[test]
fn leading_lines_of_valid_input_are_never_invalid() {
    for text in cases(VALID) {
        for (end, _) in text.match_indices('\n') {
            if let Err(err) = parse(&text[..=end]) {
                assert!(err.is_incomplete(), "{:?}: {err}", &text[..=end]);
            }
        }
    }
}

#[test]
fn reading_line_by_line_gives_the_same_tree() {
    for text in cases(VALID) {
        let mut lines = Lines::new(&text);
        let trees = parse_all(Parser::from_source(&mut lines)).unwrap();
        let trees: Vec<String> = trees.iter().map(render).collect();
        let whole: Vec<String> = parse(&text).unwrap().iter().map(render).collect();
        assert_eq!(trees, whole, "{text:?}");
    }
}

#[test]
fn reads_no_further_than_the_command_needs() {
    let mut lines = Lines::new("if a\nthen cat <<E\nx\nE\nfi\n\nb\n");
    let mut parser = Parser::from_source(&mut lines);
    assert_eq!(parser.next_command().unwrap().unwrap().items.len(), 1);
    assert_eq!(parser.text(), b"if a\nthen cat <<E\nx\nE\nfi\n");
    // 空行でも一度戻るので、対話なら新しいプロンプトを出せる。
    assert!(parser.next_command().unwrap().unwrap().items.is_empty());
    drop(parser);
    assert_eq!(lines.read, 6);
    assert_eq!(lines.continued, [false, true, true, true, true, false]);
}

#[test]
fn continues_with_the_next_line_after_an_error() {
    let mut lines = Lines::new("a\n(\n)\nb 'c\n'; d\n");
    let mut parser = Parser::from_source(&mut lines);
    assert!(parser.next_command().is_ok());
    let err = parser.next_command().unwrap_err();
    assert_eq!(
        (err.line, err.to_string()),
        (3, "syntax error: unexpected `)`, expected a command".into())
    );
    assert_eq!(parser.next_command().unwrap().unwrap().items.len(), 2);
    assert_eq!(parser.next_command().unwrap(), None);
}

/// エラーになったコマンドの途中の状態が、次のコマンドに混ざらない。
#[test]
fn an_error_leaves_nothing_for_the_next_command() {
    for (text, expected) in [
        // 使っていないトークン `b`。
        ("a (b)\nc\n", "c;"),
        // 本文を待っているヒアドキュメント。
        ("a <<E )\nb\nc\n", "b;\nc;"),
        // `$((` が算術展開ではないとわかった位置。
        ("a $((b) ) )\nc $((1))\n", "c $((1));"),
    ] {
        let mut lines = Lines::new(text);
        let mut parser = Parser::from_source(&mut lines);
        assert!(parser.next_command().is_err(), "{text:?}");
        let lists = parse_all(parser).unwrap();
        let lists: Vec<String> = lists.iter().map(render).collect();
        assert_eq!(lists.join("\n"), expected, "{text:?}");
    }
}

#[test]
fn read_errors_are_passed_on() {
    struct Interrupted;
    impl Source for Interrupted {
        fn read_line(&mut self, _: &mut Vec<u8>, _: bool) -> io::Result<bool> {
            Err(io::ErrorKind::Interrupted.into())
        }
    }
    let err = Parser::from_source(&mut Interrupted)
        .next_command()
        .unwrap_err();
    assert!(matches!(err.kind, ErrorKind::Read(err) if err.kind() == io::ErrorKind::Interrupted));
}

#[test]
fn lists_and_pipelines() {
    for (text, expected) in [
        ("a b; c & d", "a b; c & d;"),
        // 番号になるのは、`<` か `>` の前だけ。
        ("a 2&", "a 2 &"),
        ("a && b || c | d", "a && b || c | d;"),
        ("! a | b && ! c", "! a | b && ! c;"),
        ("a\n\nb # c", "a;\nb;"),
        // コメントの行は、`\` で終わっても次の行につながらない。
        ("a # b\\\nc", "a;\nc;"),
    ] {
        assert_eq!(tree(text), expected, "{text:?}");
    }
}

#[test]
fn compound_commands() {
    for (text, expected) in [
        ("{ a; b & }", "{a; b &};"),
        ("(a\nb) >c", "(a; b;) >c;"),
        (
            "if a; then b; elif c\nthen d; else e; fi",
            "if{a;}then{b;}if{c;}then{d;}else{e;};",
        ),
        ("until a; do b; done", "until{a;}do{b;};"),
        ("while a; do b; done", "while{a;}do{b;};"),
        ("for x do a; done", "for x do{a;};"),
        ("for x in; do a; done", "for x in() do{a;};"),
        ("for x in a b; do c; done", "for x in(a b) do{c;};"),
        (
            "case a in (b|c) d;; e) f;& g) esac",
            "case a {b|c){d;} e){f;}& g){}};",
        ),
        ("f() { a; } >b", "f()={a;} >b;"),
    ] {
        assert_eq!(tree(text), expected, "{text:?}");
    }
}

#[test]
fn simple_commands() {
    for (text, expected) in [
        ("a=1 >b c=2 d e=3 <f", "a=(1) c=(2) d e=3 >b <f;"),
        ("a= b", "a=() b;"),
        ("2>a 3<&- b 4", "b 4 2>a 3<&-;"),
        ("a >|b >>c <>d <&e >&f", "a >|b >>c <>d <&e >&f;"),
        // 名前ではない語や、引用された語は、代入にならない。
        ("1a=b a\\=b", "1a=b a‘=’b;"),
        ("\\a=b", "‘a’=b;"),
    ] {
        assert_eq!(tree(text), expected, "{text:?}");
    }
}

#[test]
fn quotes() {
    for (text, expected) in [
        (r"a\b'c d'", "a‘b’‘c d’;"),
        (r#"a "b\"\$\x'" """#, r#"a “b"$\x'” “”;"#),
        (r#"\" \' \} \; \&"#, r#"‘"’ ‘'’ ‘}’ ‘;’ ‘&’;"#),
        ("a\\\nb", "ab;"),
        ("\"a\\\nb\"", "“ab”;"),
        (r"$'a\tb\x41\101\e\\\'\cA'", "‘a\tbAA\u{1b}\\'\u{1}’;"),
        // 規格が決めていない組み合わせは `\` を残し、ヌル文字から後ろは捨てる。
        (r"$'\q' $'a\0b'c", r"‘\q’ ‘a’c;"),
        ("\\あい", "‘あ’い;"),
        ("a\\", "a\\;"),
    ] {
        assert_eq!(tree(text), expected, "{text:?}");
    }
}

#[test]
fn parameter_expansion() {
    for (text, expected) in [
        ("$a_1-$1a$10", "${a_1}-${1}a${1}0;"),
        ("${010}${99999999999}", "${10}${4294967295};"),
        ("$@$*$#$?$-$$$!$0", "${@}${*}${#}${?}${-}${$}${!}${0};"),
        ("$ $% \"$\"", "$ $% “$”;"),
        ("${#}${#a}${##}${#-}", "${#}${len a}${len #}${len -};"),
        ("${#-a}${##a}${#%%}", "${#-a}${##a}${#%%};"),
        ("${a:-b c}", "${a:-b c};"),
        (
            "${a#*/}${a##*/}${a%/*}${a%%/*}",
            "${a#*/}${a##*/}${a%/*}${a%%/*};",
        ),
        ("${a-'}'}", "${a-‘}’};"),
        // 引用符の中では、`'` は値の側ではただの文字で、パターンの側では引用符。
        ("\"${a-'b}\"", "“${a-'b}”;"),
        ("\"${a%'}'}\"", "“${a%‘}’}”;"),
        ("\"${a-\\}}\"", "“${a-}}”;"),
        ("${a\\\nb-c}", "${ab-c};"),
        ("${a!} ${} ${a:b}", "<bad ${a!}> <bad ${}> <bad ${a:b}>;"),
    ] {
        assert_eq!(tree(text), expected, "{text:?}");
    }
}

#[test]
fn command_substitution_and_arithmetic_expansion() {
    for (text, expected) in [
        ("$(a; b)$()", "$(a; b;)$();"),
        ("\"$(a \"b\")\"", "“$(a “b”;)”;"),
        ("$(a # )\n)", "$(a;);"),
        ("$(case a in b) c;; esac)", "$(case a {b){c;}};);"),
        ("`a \\`b\\` \\$c`", "$(a $(b;) ${c};);"),
        // `\"` が `"` になるのは、外側に引用符があるときだけ。
        ("\"`a \\\"b\\\"`\" `a \\\"b`", "“$(a “b”;)” $(a ‘\"’b;);"),
        ("\"${a-`b \\\"c\\\"`}\"", "“${a-$(b “c”;)}”;"),
        ("$((1 + (2) * $a))", "$((1 + (2) * ${a}));"),
        ("$((a) | b)", "$((a;) | b;);"),
        ("$((a); (b))", "$((a;); (b;););"),
        // サブシェルの中の、`$((1))` という名前のコマンド。
        ("$(($((1)) ) )", "$(($((1));););"),
    ] {
        assert_eq!(tree(text), expected, "{text:?}");
    }
}

/// 算術展開として読んでみて、だめだったときに、ほかの部分へ影響を残さない。
#[test]
fn falling_back_from_arithmetic_expansion_loses_nothing() {
    for (text, expected) in [
        (
            "a <<E $((: '$(;)' ) )\nb\nE\n",
            "a $((: ‘$(;)’;);) <<{b\n};",
        ),
        (
            "a <<A $((: '$(;)' ) ) <<B\n1\nA\n2\nB\n",
            "a $((: ‘$(;)’;);) <<{1\n} <<{2\n};",
        ),
        ("a <<E $((1))\nb\nE\n", "a $((1)) <<{b\n};"),
        ("a $((b '$([[ x ]])' ) )", "a $((b ‘$([[ x ]])’;););"),
        ("a $((b '$(c (d)' ) )", "a $((b ‘$(c (d)’;););"),
        (
            "a $((: '((' ) )\nb\ncase a in c) d;; esac\ne\n",
            "a $((: ‘((’;););\nb;\ncase a {c){d;}};\ne;",
        ),
    ] {
        assert_eq!(tree(text), expected, "{text:?}");
        let mut lines = Lines::new(text);
        let lists = parse_all(Parser::from_source(&mut lines)).unwrap();
        let lists: Vec<String> = lists.iter().map(render).collect();
        assert_eq!(lists.join("\n"), expected, "{text:?}");
    }

    // 先まで読んだあとでも、行番号はずれない。
    let text = "a $((: '((' ) )\nb\nc)\n";
    let mut lines = Lines::new(text);
    for err in [
        parse(text).unwrap_err(),
        parse_all(Parser::from_source(&mut lines)).unwrap_err(),
    ] {
        assert_eq!(err.line, 3);
        assert_eq!(err.to_string(), "syntax error: unexpected `)`");
    }
}

#[test]
fn tilde_expansion() {
    for (text, expected) in [
        ("~ ~a ~/b ~a/~", "<~> <~a> <~>/b <~a>/~;"),
        // 引用や展開を含む名前は、展開しない。
        ("~'a' ~$a \\~ a~ \"~\"", "~‘a’ ~${a} ‘~’ a~ “~”;"),
        ("a=~:~b/c:d~:~", "a=(<~>:<~b>/c:d~:<~>);"),
        ("a=${b-~:~/c:d~}:~", "a=(${b-<~>:<~>/c:d~}:<~>);"),
        (
            "a=${b-${c=x:~d}~}\"${b-~}\"",
            "a=(${b-${c=x:<~d>}~}“${b-~}”);",
        ),
        ("a ${b-~:~}", "a ${b-<~:~>};"),
        ("a=~$b:~", "a=(~${b}:<~>);"),
        (
            "export a=~:b~:~/c ~ d=b~",
            "export a=<~>:b~:<~>/c <~> d=b~;",
        ),
        ("'readonly' a=~$b:~ $c=~", "‘readonly’ a=~${b}:<~> ${c}=~;"),
        ("$a export b=~", "${a} export b=~;"),
        ("a b=~ >~/c", "a b=~ ><~>/c;"),
        ("${a-~/b} \"${a-~}\"", "${a-<~>/b} “${a-~}”;"),
    ] {
        assert_eq!(tree(text), expected, "{text:?}");
    }
}

#[test]
fn here_documents() {
    for (text, expected) in [
        (
            "a <<E\nb $c `d` \\$e \\f \"\nE\n",
            "a <<{b ${c} $(d;) $e \\f \"\n};",
        ),
        ("a <<'E'\n$b \\\n`\nE\n", "a <<{$b \\\n`\n};"),
        ("a <<-E\n\t\tb\tc\n\tE\n", "a <<{b\tc\n};"),
        ("a <<A 3<<B; c\n1\nA\n2\nB\n", "a <<{1\n} 3<<{2\n}; c;"),
        ("a <<E\nE\nb", "a <<{};\nb;"),
        // 区切りの前の行が `\` で終わると、つながって区切りではなくなる。
        ("a <<E\nb\\\nE\nE", "a <<{bE\n};"),
        ("a <<EF\nb\nE\\\nF\n", "a <<{b\n};"),
        ("a <<E\nb\\\\\nE\nc", "a <<{b\\\n};\nc;"),
        // `<<-` で除くのは、つないだあとの行の先頭のタブだけ。
        ("a <<-E\n\tb\\\n\tc\n\tE\n", "a <<{b\tc\n};"),
        ("a <<$x\nb\n$x\n", "a <<{b\n};"),
        ("$(a <<E\nb\nE\n) <<F\nc\nF\n", "$(a <<{b\n};) <<{c\n};"),
        ("$(a <<E)\nb\nE\n", "$(a <<{b\n};);"),
        ("a <<-E\n\t\\\n\tb\n\tE\n", "a <<{b\n};"),
        ("a <<$'E'\n$b\nE\n", "a <<{$b\n};"),
        ("a <<E$'\\x46\\''\\G\n$b\nEF'G\n", "a <<{$b\n};"),
        ("a <<$$'E'\nb\n$$E\n", "a <<{b\n};"),
        ("a <<E`\\\\'`\nb\nE`\\'`\n", "a <<{b\n};"),
        ("a <<\"E\\x\"\nb\nE\\x\n", "a <<{b\n};"),
    ] {
        assert_eq!(tree(text), expected, "{text:?}");
    }
}

#[test]
fn positions_point_into_the_original_input() {
    let text = "a b$c >d | {\n  e \"f`g \\`h\\``\"; }\n";
    let list = &parse(text).unwrap()[0];
    let source = |span: Span| &text[span.start as usize..span.end as usize];

    let pipeline = &list.items[0].and_or.first;
    assert_eq!(source(pipeline.span), text.trim_end());
    let first = &pipeline.commands[0];
    assert_eq!(source(first.span), "a b$c >d");
    assert_eq!(source(first.redirects[0].span), ">d");
    let CommandKind::Simple(simple) = &first.kind else {
        panic!("{first:?}");
    };
    assert_eq!(source(simple.words[1].span), "b$c");
    assert_eq!(source(simple.words[1].parts[1].span), "$c");

    // `\` を外して解析した中身も、元の入力の位置を指す。
    let words = render::words_with_spans(list);
    let inner: Vec<_> = words
        .iter()
        .map(|(word, span)| (word.as_str(), source(*span)))
        .collect();
    assert!(inner.contains(&("g", "g")), "{inner:?}");
    assert!(inner.contains(&("h", "h")), "{inner:?}");
}

#[test]
fn positions_inside_a_here_document_skip_the_removed_tabs() {
    let text = "a <<-E\n\tb\n\t\t$(c d)\n\tE\n";
    let list = &parse(text).unwrap()[0];
    let words = render::words_with_spans(list);
    let span = |name| words.iter().find(|(word, _)| word == name).unwrap().1;
    for name in ["c", "d"] {
        let Span { start, end } = span(name);
        assert_eq!(&text[start as usize..end as usize], name);
    }
    let redirect = &list.items[0].and_or.first.commands[0].redirects[0];
    let RedirectTarget::HereDoc(here_doc) = &redirect.target else {
        panic!("{redirect:?}");
    };
    let Span { start, end } = here_doc.body().span;
    assert_eq!(&text[start as usize..end as usize], "\tb\n\t\t$(c d)\n");
}

/// 行番号は構文木が持つので、次のコマンドを読んだあとも変わらない。
#[test]
fn commands_remember_their_line() {
    let text = include_str!("syntax/lines.sh");
    let mut lines = Lines::new(text);
    for parser in [Parser::new(text), Parser::from_source(&mut lines)] {
        let lists = parse_all(parser).unwrap();
        let commands: Vec<_> = lists.iter().flat_map(render::commands_with_lines).collect();
        for (name, line) in &commands {
            if let Some(expected) = name.strip_prefix('l') {
                assert_eq!(expected, line.to_string(), "{commands:?}");
            }
        }
        for command in [("f", 11), ("if", 13), ("(", 16), ("l25", 25)] {
            let command = (command.0.to_owned(), command.1);
            assert!(commands.contains(&command), "{command:?}: {commands:?}");
        }
    }
}

#[test]
fn errors_say_what_and_where() {
    for (text, line, message) in [
        ("a\n\nb ; ; c", 3, "syntax error: unexpected `;`"),
        // 閉じていない構文では、開いた行を示す。
        (
            "if a\nthen b\n",
            1,
            "syntax error: unexpected end of input, expected `fi`",
        ),
        (
            "a\nb 'c\nd\n",
            2,
            "syntax error: unexpected end of input, expected `'`",
        ),
        (
            "a <<E\nb\n",
            1,
            "syntax error: unexpected end of input, expected `E` to end the here-document",
        ),
        (
            "a ${b\\\n-c\n",
            1,
            "syntax error: unexpected end of input, expected `}`",
        ),
        ("a\n[\\\n[ b ]]", 2, "`[[` is not supported yet"),
        ("a\nb `c\nif d`", 3, "syntax error: expected `then`"),
        (
            "while a\nfi",
            2,
            "syntax error: unexpected `fi`, expected `do`",
        ),
    ] {
        let err = parse(text).unwrap_err();
        assert_eq!(
            (err.line, err.to_string().as_str()),
            (line, message),
            "{text:?}"
        );
    }
}

/// スタックを使い切って落ちたり、終わらなくなったりしない。
#[test]
fn deep_nesting_is_an_error() {
    // テストのスレッドは 2 MB しかないので、本体のスレッドと同じ大きさにする。
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(check_deep_nesting)
        .unwrap()
        .join()
        .unwrap();
}

fn check_deep_nesting() {
    for (open, close) in [
        ("(", ")"),
        ("{ ", "; }"),
        ("$(", ")"),
        ("$((", "))"),
        ("$((", ") )"),
        ("${a-", "}"),
        ("\"${a-", "}\""),
        ("\"$(", ")\""),
        ("if ", "; then a; fi"),
        ("case a in a) ", ";; esac"),
        ("f() { ", "; }"),
    ] {
        let nest = |depth: usize| open.repeat(depth) + "a" + &close.repeat(depth);
        let started = Instant::now();
        if let Err(err) = parse(&nest(60)) {
            panic!("{open}: {err}");
        }
        let err = parse(&nest(100_000)).unwrap_err();
        assert_eq!(err.to_string(), "syntax error: nested too deeply", "{open}");
        assert!(started.elapsed() < Duration::from_secs(5), "{open}");
    }
}

/// 読み直しや数え直しを重ねて、急に遅くなることがない。
#[test]
fn parsing_time_does_not_explode() {
    let nested_here_docs = (0..25).fold("x".to_owned(), |inner, i| {
        format!("$((cat <<E{i}\n{inner}\nE{i}\n) )")
    });
    let continued = format!("cat <<E\n{}\nE\n", "aaaaaaaaaa\\\n".repeat(20_000));
    let fallbacks = ": $((a '((' ) )\n".repeat(100) + "b)\n";
    for text in [&nested_here_docs, &continued, &fallbacks] {
        let started = Instant::now();
        let _ = parse(text);
        let elapsed = started.elapsed();
        let head: String = text.chars().take(20).collect();
        assert!(elapsed < Duration::from_secs(5), "{head:?}: {elapsed:?}");
    }
}

/// どんな入力でも panic せず、位置は入力の中に収まる。
#[test]
fn survives_mangled_input() {
    let corpus: Vec<String> = [VALID, INVALID, INCOMPLETE]
        .into_iter()
        .flat_map(cases)
        .collect();
    let tokens: Vec<&str> =
        "$( $(( )) ) ( ${ } { \" ' ` \\ \\\n \n ; ;; & && | || < > << <<- \t ~ : = # E $' é"
            .split(' ')
            .chain([" ", "\0"])
            .collect();

    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    for _ in 0..20_000 {
        let mut text = corpus[random.below(corpus.len())].clone().into_bytes();
        for _ in 0..=random.below(3) {
            let at = random.below(text.len() + 1);
            match random.below(4) {
                0 => text.truncate(at),
                1 if at < text.len() => drop(text.remove(at)),
                2 => {
                    let other = &corpus[random.below(corpus.len())];
                    text.splice(at..at, other.bytes());
                }
                _ => {
                    let token = tokens[random.below(tokens.len())];
                    text.splice(at..at, token.bytes());
                }
            }
        }
        check_mangled(&text);
    }
}

fn check_mangled(text: &[u8]) {
    let check = |span: Span| {
        assert!(
            span.start <= span.end && span.end as usize <= text.len() + 1,
            "{span:?} in {}",
            text.escape_ascii()
        );
    };
    let mut parser = Parser::new(text);
    loop {
        match parser.next_command() {
            Ok(Some(list)) => {
                for (_, span) in render::words_with_spans(&list) {
                    check(span);
                }
            }
            Ok(None) => break,
            Err(err) => {
                check(err.span);
                break;
            }
        }
    }
}

/// 毎回同じ列になる、簡単な乱数(xorshift)。
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }
}
