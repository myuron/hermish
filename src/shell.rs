//! シェルの状態と、読む → 解析する → 実行する のループ。

use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt::Display;
use std::fs::File;
use std::io::{self, IsTerminal};

use hermish::syntax::ast::{CommandKind, List};
use hermish::syntax::{ErrorKind, Parser, Source};

use crate::builtins::{self, Flow};
use crate::exec;
use crate::expand;
use crate::input::{self, LineReader};
use crate::message;
use crate::process::Ended;
use crate::signals;
use crate::support;

pub struct Shell {
    /// 子プロセスに渡す環境変数。
    pub env: HashMap<OsString, OsString>,
    /// 直前のコマンドの終了ステータス。
    pub last_status: u8,
    /// 実行中のコマンドが始まる行。
    line: usize,
    interactive: bool,
}

impl Shell {
    pub fn new() -> Self {
        let mut shell = Shell {
            env: std::env::vars_os().collect(),
            last_status: 0,
            line: 1,
            // 対話かどうかは、POSIX の sh と同じく標準入力と標準エラーで決める。
            interactive: io::stdin().is_terminal() && io::stderr().is_terminal(),
        };
        // 引き継いだ PWD が実際の現在地と違うことがあるので、合わせておく。
        if let Ok(cwd) = builtins::logical_cwd(&shell) {
            shell.env.insert("PWD".into(), cwd.into());
        }
        shell
    }

    /// EOF か `exit` まで実行し、シェル自身の終了ステータスを返す。
    pub fn run(&mut self) -> u8 {
        signals::allow_waiting();
        let mut input = match LineReader::stdin() {
            Ok(reader) => StandardInput {
                reader,
                interactive: self.interactive,
            },
            Err(err) => {
                message::error(format_args!("cannot read standard input: {err}"));
                return 2;
            }
        };
        if self.interactive {
            signals::install_interactive_handlers();
        }

        let mut parser = Parser::from_source(&mut input);
        loop {
            match parser.next_command() {
                Ok(Some(list)) => {
                    let flow = match support::check(&list, parser.text()) {
                        Ok(()) => self.run_list(&list),
                        Err(err) => {
                            parser.discard_rest();
                            self.line = err.line;
                            self.reject(err)
                        }
                    };
                    if let Flow::Exit(status) = flow {
                        return status;
                    }
                }
                Ok(None) => {
                    if self.interactive {
                        message::write("\n");
                    }
                    return self.last_status;
                }
                Err(err) => match err.kind {
                    ErrorKind::Read(err) if err.kind() == io::ErrorKind::Interrupted => {
                        message::write("\n");
                        self.last_status = 128 + libc::SIGINT as u8;
                    }
                    ErrorKind::Read(err) => {
                        message::error(format_args!("cannot read standard input: {err}"));
                        return 2;
                    }
                    _ => {
                        // 続きを待つプロンプトで Ctrl-D が押されると、行の途中で終わる。
                        if self.interactive && err.is_incomplete() {
                            message::write("\n");
                        }
                        self.line = err.line;
                        if let Flow::Exit(status) = self.reject(&err) {
                            return status;
                        }
                    }
                },
            }
        }
    }

    /// `support::check` を通ったコマンドを実行する。
    fn run_list(&mut self, list: &List) -> Flow {
        let Some(item) = list.items.first() else {
            return Flow::Continue;
        };
        let command = &item.and_or.first.commands[0];
        let CommandKind::Simple(simple) = &command.kind else {
            unreachable!("support::check() rejects other commands");
        };
        self.line = command.line;

        let words = expand::words(&simple.words);
        if let Some(builtin) = builtins::find(&words[0]) {
            return builtin(self, &words[1..]);
        }
        let ended = exec::run(self, words);
        self.last_status = ended.status();
        if self.interactive && ended == Ended::Signaled(libc::SIGINT) {
            message::write("\n");
        }
        Flow::Continue
    }

    /// エラーを出す。対話でなければ、どこで起きたかがわかるように、行番号を付ける。
    pub fn error(&self, text: impl Display) {
        match self.interactive {
            true => message::error(text),
            false => message::error(format_args!("line {}: {text}", self.line)),
        }
    }

    /// 正しく実行できないコマンドを断る。
    ///
    /// 構文が間違っていると、続きの行は、断ったコマンドの一部かもしれない。単独で実行
    /// すると危ないので、対話でなければ終わり、対話なら、貼り付けなどですでに届いている
    /// 行を捨てる。
    fn reject(&mut self, message: impl Display) -> Flow {
        self.error(message);
        self.last_status = 2;
        if !self.interactive {
            return Flow::Exit(2);
        }
        input::discard_typed_lines();
        Flow::Continue
    }
}

/// パーサに標準入力の行を渡す。対話なら、読む前にプロンプトを出す。
struct StandardInput {
    reader: LineReader<File>,
    interactive: bool,
}

impl Source for StandardInput {
    fn read_line(&mut self, text: &mut Vec<u8>, continued: bool) -> io::Result<bool> {
        if self.interactive {
            signals::forget_interrupt();
            message::write(if continued { "> " } else { "$ " });
            if !signals::wait_for_input()? {
                return Err(io::ErrorKind::Interrupted.into());
            }
        }
        self.reader.read_line(text)
    }
}
