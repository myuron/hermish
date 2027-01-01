//! シェルの状態と、読む → 解析する → 実行する のループ。

use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt::Display;
use std::fs::File;
use std::io::{self, IsTerminal, Write};

use crate::builtins::{self, Flow};
use crate::exec;
use crate::input::{self, Input, LineReader};
use crate::parse;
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
        let mut reader = match LineReader::stdin() {
            Ok(reader) => reader,
            Err(err) => {
                eprintln!("hermish: cannot read standard input: {err}");
                return 2;
            }
        };
        if self.interactive {
            signals::install_interactive_handlers();
        }

        loop {
            match self.read(&mut reader) {
                Ok(Input::Line(line)) => {
                    if let Flow::Exit(status) = self.run_line(&line) {
                        return status;
                    }
                }
                Ok(Input::Interrupted) => {
                    eprintln!();
                    self.last_status = 128 + libc::SIGINT as u8;
                }
                Ok(Input::Eof) => {
                    if self.interactive {
                        eprintln!();
                    }
                    return self.last_status;
                }
                Err(err) => {
                    eprintln!("hermish: cannot read standard input: {err}");
                    return 2;
                }
            }
        }
    }

    fn read(&self, reader: &mut LineReader<File>) -> io::Result<Input> {
        if self.interactive {
            signals::forget_interrupt();
            prompt();
            if !signals::wait_for_input()? {
                return Ok(Input::Interrupted);
            }
        }
        reader.read_line()
    }

    fn run_line(&mut self, line: &[u8]) -> Flow {
        let command = match parse::parse(line) {
            Ok(Some(command)) => command,
            Ok(None) => return Flow::Continue,
            Err(err) => return self.reject(err),
        };

        if let Some(builtin) = builtins::find(&command.name) {
            return builtin(self, &command.args);
        }
        if builtins::is_unsupported_special(&command.name) {
            return self.reject(format_args!(
                "{}: not supported yet",
                command.name.display()
            ));
        }

        self.last_status = exec::run(self, &command);
        if self.interactive && self.last_status == 128 + libc::SIGINT as u8 {
            eprintln!();
        }
        Flow::Continue
    }

    /// 正しく実行できない行を断る。
    ///
    /// 続きの行は、断った構文の一部かもしれない。単独で実行すると危ないので、対話で
    /// なければ終わり、対話なら、貼り付けなどですでに届いている行を捨てる。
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

fn prompt() {
    let mut stderr = io::stderr();
    // プロンプトを出せなくても、入力は読み続ける。
    let _ = stderr.write_all(b"$ ");
    let _ = stderr.flush();
}
