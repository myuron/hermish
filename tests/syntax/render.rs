//! 構文木を、テストで比べやすい短い文字列にする。

use hermish::syntax::Span;
use hermish::syntax::ast::*;

/// `;` や `&` で終わる形にそろえる。引用は `‘...’`、`"..."` は `“...”`、展開は `${...}`
/// か `$(...)`、チルダ展開は `<~...>` になる。引用の記号を変えるのは、ただの文字の `'` や
/// `"` と見分けるため。
pub fn render(list: &List) -> String {
    let items: Vec<String> = list.items.iter().map(item).collect();
    items.join(" ")
}

fn item(item: &ListItem) -> String {
    let mut text = pipeline(&item.and_or.first);
    for (connector, next) in &item.and_or.rest {
        text += match connector {
            Connector::And => " && ",
            Connector::Or => " || ",
        };
        text += &pipeline(next);
    }
    text + if item.background { " &" } else { ";" }
}

fn pipeline(pipeline: &Pipeline) -> String {
    let commands: Vec<String> = pipeline.commands.iter().map(command).collect();
    let bang = if pipeline.negated { "! " } else { "" };
    bang.to_owned() + &commands.join(" | ")
}

fn command(command: &Command) -> String {
    let mut fields = vec![match &command.kind {
        CommandKind::Simple(simple) => {
            let assignments = simple
                .assignments
                .iter()
                .map(|a| format!("{}=({})", a.name, parts(&a.value.parts)));
            let fields: Vec<String> = assignments.chain(simple.words.iter().map(word)).collect();
            fields.join(" ")
        }
        CommandKind::Group(list) => format!("{{{}}}", render(list)),
        CommandKind::Subshell(list) => format!("({})", render(list)),
        CommandKind::For(f) => {
            let words = match &f.words {
                Some(list) => format!(" in({})", words(list, " ")),
                None => String::new(),
            };
            format!("for {}{words} do{{{}}}", f.variable, render(&f.body))
        }
        CommandKind::Case(case) => {
            let items: Vec<String> = case
                .items
                .iter()
                .map(|item| {
                    let patterns = words(&item.patterns, "|");
                    let end = if item.falls_through { "&" } else { "" };
                    format!("{patterns}){{{}}}{end}", render(&item.body))
                })
                .collect();
            format!("case {} {{{}}}", word(&case.word), items.join(" "))
        }
        CommandKind::If(clause) => {
            let mut text = String::new();
            for (condition, body) in &clause.branches {
                text += &format!("if{{{}}}then{{{}}}", render(condition), render(body));
            }
            if let Some(body) = &clause.otherwise {
                text += &format!("else{{{}}}", render(body));
            }
            text
        }
        CommandKind::Loop(l) => {
            let keyword = if l.until { "until" } else { "while" };
            let (condition, body) = (render(&l.condition), render(&l.body));
            format!("{keyword}{{{condition}}}do{{{body}}}")
        }
        CommandKind::Function(f) => format!("{}()={}", f.name, self::command(&f.body)),
    }];
    fields.extend(command.redirects.iter().map(redirect));
    fields.retain(|field| !field.is_empty());
    fields.join(" ")
}

fn redirect(redirect: &Redirect) -> String {
    let fd = redirect.fd.map_or(String::new(), |fd| fd.to_string());
    match &redirect.target {
        RedirectTarget::File(op, target) => {
            let op = match op {
                RedirectOp::Read => "<",
                RedirectOp::Write => ">",
                RedirectOp::Clobber => ">|",
                RedirectOp::Append => ">>",
                RedirectOp::ReadWrite => "<>",
                RedirectOp::DuplicateInput => "<&",
                RedirectOp::DuplicateOutput => ">&",
            };
            format!("{fd}{op}{}", word(target))
        }
        RedirectTarget::HereDoc(here_doc) => {
            format!("{fd}<<{{{}}}", parts(&here_doc.body().parts))
        }
    }
}

fn words(list: &[Word], separator: &str) -> String {
    let words: Vec<String> = list.iter().map(word).collect();
    words.join(separator)
}

fn word(word: &Word) -> String {
    parts(&word.parts)
}

fn parts(list: &[WordPart]) -> String {
    list.iter().map(part).collect()
}

fn part(part: &WordPart) -> String {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    match &part.kind {
        PartKind::Literal(literal) => text(literal),
        PartKind::Quoted(quoted) => format!("‘{}’", text(quoted)),
        PartKind::DoubleQuoted(inner) => format!("“{}”", parts(inner)),
        PartKind::Tilde(user) => format!("<~{}>", text(user)),
        PartKind::Parameter(expansion) => parameter(expansion),
        PartKind::Command(list) => format!("$({})", render(list)),
        PartKind::Arithmetic(inner) => format!("$(({}))", parts(inner)),
        PartKind::BadSubstitution(source) => format!("<bad {}>", text(source)),
    }
}

fn parameter(expansion: &ParameterExpansion) -> String {
    let name = match &expansion.parameter {
        Parameter::Variable(name) => name.clone(),
        Parameter::Positional(number) => number.to_string(),
        Parameter::Special(special) => match special {
            SpecialParameter::At => "@",
            SpecialParameter::Star => "*",
            SpecialParameter::Count => "#",
            SpecialParameter::Status => "?",
            SpecialParameter::Options => "-",
            SpecialParameter::ShellPid => "$",
            SpecialParameter::BackgroundPid => "!",
        }
        .into(),
    };
    match &expansion.op {
        ParameterOp::Value => format!("${{{name}}}"),
        ParameterOp::Length => format!("${{len {name}}}"),
        ParameterOp::Substitute {
            kind,
            or_empty,
            word: value,
        } => {
            let colon = if *or_empty { ":" } else { "" };
            let op = match kind {
                Substitute::Default => "-",
                Substitute::Assign => "=",
                Substitute::Error => "?",
                Substitute::Alternative => "+",
            };
            format!("${{{name}{colon}{op}{}}}", word(value))
        }
        ParameterOp::Remove {
            side,
            longest,
            pattern,
        } => {
            let op = match side {
                Side::Prefix => "#",
                Side::Suffix => "%",
            };
            let op = op.repeat(1 + usize::from(*longest));
            format!("${{{name}{op}{}}}", word(pattern))
        }
    }
}

/// 木の中のすべての語と部品を、入れ子の中まで集める。
pub fn words_with_spans(list: &List) -> Vec<(String, Span)> {
    let mut found = Found::default();
    collect_list(list, &mut found);
    found.words
}

/// 木の中のすべてのコマンドの、最初の語か種類と、行番号。
pub fn commands_with_lines(list: &List) -> Vec<(String, usize)> {
    let mut found = Found::default();
    collect_list(list, &mut found);
    found.commands
}

#[derive(Default)]
struct Found {
    words: Vec<(String, Span)>,
    commands: Vec<(String, usize)>,
}

fn collect_list(list: &List, found: &mut Found) {
    for item in &list.items {
        let rest = item.and_or.rest.iter().map(|(_, pipeline)| pipeline);
        for pipeline in std::iter::once(&item.and_or.first).chain(rest) {
            found.words.push(("".into(), pipeline.span));
            for command in &pipeline.commands {
                collect_command(command, found);
            }
        }
    }
}

fn collect_command(command: &Command, found: &mut Found) {
    found.words.push(("".into(), command.span));
    let name = match &command.kind {
        CommandKind::Simple(simple) => simple.words.first().map(word).unwrap_or_default(),
        CommandKind::Group(_) => "{".into(),
        CommandKind::Subshell(_) => "(".into(),
        CommandKind::For(_) => "for".into(),
        CommandKind::Case(_) => "case".into(),
        CommandKind::If(_) => "if".into(),
        CommandKind::Loop(_) => "loop".into(),
        CommandKind::Function(f) => f.name.clone(),
    };
    found.commands.push((name, command.line));
    match &command.kind {
        CommandKind::Simple(simple) => {
            for assignment in &simple.assignments {
                found.words.push(("".into(), assignment.span));
                collect_word(&assignment.value, found);
            }
            collect_words(&simple.words, found);
        }
        CommandKind::Group(list) | CommandKind::Subshell(list) => collect_list(list, found),
        CommandKind::For(f) => {
            collect_words(f.words.as_deref().unwrap_or_default(), found);
            collect_list(&f.body, found);
        }
        CommandKind::Case(case) => {
            collect_word(&case.word, found);
            for item in &case.items {
                collect_words(&item.patterns, found);
                collect_list(&item.body, found);
            }
        }
        CommandKind::If(clause) => {
            for (condition, body) in &clause.branches {
                collect_list(condition, found);
                collect_list(body, found);
            }
            if let Some(body) = &clause.otherwise {
                collect_list(body, found);
            }
        }
        CommandKind::Loop(l) => {
            collect_list(&l.condition, found);
            collect_list(&l.body, found);
        }
        CommandKind::Function(f) => collect_command(&f.body, found),
    }
    for redirect in &command.redirects {
        found.words.push(("".into(), redirect.span));
        match &redirect.target {
            RedirectTarget::File(_, word) => collect_word(word, found),
            RedirectTarget::HereDoc(here_doc) => collect_word(here_doc.body(), found),
        }
    }
}

fn collect_words(words: &[Word], found: &mut Found) {
    for word in words {
        collect_word(word, found);
    }
}

fn collect_word(word: &Word, found: &mut Found) {
    found.words.push((self::word(word), word.span));
    collect_parts(&word.parts, found);
}

fn collect_parts(parts: &[WordPart], found: &mut Found) {
    for part in parts {
        found.words.push(("".into(), part.span));
        match &part.kind {
            PartKind::DoubleQuoted(inner) | PartKind::Arithmetic(inner) => {
                collect_parts(inner, found)
            }
            PartKind::Command(list) => collect_list(list, found),
            PartKind::Parameter(expansion) => match &expansion.op {
                ParameterOp::Substitute { word, .. }
                | ParameterOp::Remove { pattern: word, .. } => collect_word(word, found),
                ParameterOp::Value | ParameterOp::Length => {}
            },
            _ => {}
        }
    }
}
