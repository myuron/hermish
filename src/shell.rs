//! シェルの状態と、読む → 解析する → 実行する のループ。

use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt::Display;
use std::fs::File;
use std::io::{self, IsTerminal, Write};

use hermish::syntax::ast::List;
use hermish::syntax::{ErrorKind, Parser, Source};

use crate::builtins::{self, Flow};
use crate::command;
use crate::exec;
use crate::input::{self, LineReader};
use crate::signals;

pub struct Shell {
    /// 子プロセスに渡す環境変数。
    pub env: HashMap<OsString, OsString>,
    /// 直前のコマンドの終了ステータス。
    pub last_status: u8,
    interactive: bool,
}

impl Shell {
    pub fn new() -> Self {
        let mut shell = Shell {
            env: std::env::vars_os().collect(),
            last_status: 0,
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
        let mut input = match LineReader::stdin() {
            Ok(reader) => StandardInput {
                reader,
                interactive: self.interactive,
            },
            Err(err) => {
                eprintln!("hermish: cannot read standard input: {err}");
                return 2;
            }
        };
        if self.interactive {
            signals::install_interactive_handlers();
        }

        let mut parser = Parser::from_source(&mut input);
        loop {
            match parser.next_command() {
                Ok(Some(list)) => match self.run_list(&list, parser.text()) {
                    Ok(Flow::Continue) => {}
                    Ok(Flow::Exit(status)) => return status,
                    Err(message) => {
                        if let Flow::Exit(status) = self.reject(message) {
                            return status;
                        }
                        parser.discard_rest();
                    }
                },
                Ok(None) => {
                    if self.interactive {
                        eprintln!();
                    }
                    return self.last_status;
                }
                Err(err) => match err.kind {
                    ErrorKind::Read(err) if err.kind() == io::ErrorKind::Interrupted => {
                        eprintln!();
                        self.last_status = 128 + libc::SIGINT as u8;
                    }
                    ErrorKind::Read(err) => {
                        eprintln!("hermish: cannot read standard input: {err}");
                        return 2;
                    }
                    _ => {
                        // 続きを待つプロンプトで Ctrl-D が押されると、行の途中で終わる。
                        if self.interactive && err.is_incomplete() {
                            eprintln!();
                        }
                        let flow = match self.interactive {
                            true => self.reject(&err),
                            false => self.reject(format_args!("line {}: {err}", err.line)),
                        };
                        if let Flow::Exit(status) = flow {
                            return status;
                        }
                    }
                },
            }
        }
    }

    /// 実行する。まだ実行できないコマンドなら、何もせずに、その理由を返す。
    fn run_list(&mut self, list: &List, text: &[u8]) -> Result<Flow, String> {
        let Some(command) = command::from_list(list, text).map_err(|err| err.to_string())? else {
            return Ok(Flow::Continue);
        };
        if let Some(builtin) = builtins::find(&command.name) {
            return Ok(builtin(self, &command.args));
        }
        if builtins::is_unsupported(&command.name) {
            return Err(format!("{}: not supported yet", command.name.display()));
        }

        self.last_status = exec::run(self, &command);
        if self.interactive && self.last_status == 128 + libc::SIGINT as u8 {
            eprintln!();
        }
        Ok(Flow::Continue)
    }

    /// 正しく実行できないコマンドを断る。
    ///
    /// 構文が間違っていると、続きの行は、断ったコマンドの一部かもしれない。単独で実行
    /// すると危ないので、対話でなければ終わり、対話なら、貼り付けなどですでに届いている
    /// 行を捨てる。
    fn reject(&mut self, message: impl Display) -> Flow {
        eprintln!("hermish: {message}");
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
            prompt(if continued { b"> " } else { b"$ " });
            if !signals::wait_for_input()? {
                return Err(io::ErrorKind::Interrupted.into());
            }
        }
        self.reader.read_line(text)
    }
}

fn prompt(text: &[u8]) {
    let mut stderr = io::stderr();
    // プロンプトを出せなくても、入力は読み続ける。
    let _ = stderr.write_all(text);
    let _ = stderr.flush();
}
