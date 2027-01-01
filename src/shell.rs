//! シェルの状態と、読む → 解析する → 実行する のループ。

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fmt::Display;
use std::io::{self, IsTerminal};
use std::os::unix::ffi::OsStringExt;

use hermish::syntax::{ErrorKind, Parser, Source};

use crate::builtins::{self, Flow};
use crate::exec;
use crate::input::{self, LineReader, Stdin};
use crate::message::{self, describe};
use crate::signals;
use crate::support;
use crate::variables::Variables;

pub struct Shell {
    /// `$0`。起動されたときの名前。
    pub name: OsString,
    /// `$$`。サブシェルの中でも変わらない。
    pub pid: u32,
    pub variables: Variables,
    /// `$1` から順に並ぶ。`shift` を繰り返しても遅くならないように、前から取り出せる。
    pub positional: VecDeque<OsString>,
    /// 直前のコマンドの終了ステータス。
    pub last_status: u8,
    /// 実行中のコマンドが始まる行。
    pub line: usize,
    pub interactive: bool,
}

impl Shell {
    pub fn new(name: OsString) -> Self {
        let mut shell = Shell {
            name,
            pid: std::process::id(),
            variables: Variables::from_environment(std::env::vars_os()),
            positional: VecDeque::new(),
            last_status: 0,
            line: 1,
            // 対話かどうかは、POSIX の sh と同じく標準入力と標準エラーで決める。
            interactive: io::stdin().is_terminal() && io::stderr().is_terminal(),
        };
        // 引き継いだ PWD が実際の現在地と違うことがあるので、合わせておく。
        if let Ok(cwd) = builtins::logical_cwd(&shell) {
            shell.initialize("PWD", cwd.into_os_string().into_vec());
            shell.variables.export("PWD");
        }
        // 危険な IFS を受け継がないように、いつも既定の値から始める(XCU 2.5.3)。
        shell.initialize("IFS", b" \t\n".to_vec());
        let parent = std::os::unix::process::parent_id();
        shell.initialize("PPID", parent.to_string().into_bytes());
        // 代入するまでは、`expand` が実行中の行を返す。
        _ = shell.variables.unset("LINENO");
        shell
    }

    fn initialize(&mut self, name: &str, value: Vec<u8>) {
        // 読み取り専用の変数は、まだないので、失敗しない。
        _ = self.variables.set(name, value);
    }

    /// EOF か `exit` まで実行し、シェル自身の終了ステータスを返す。
    pub fn run(&mut self) -> u8 {
        signals::allow_waiting();
        let mut input = StandardInput {
            reader: LineReader { source: Stdin },
            interactive: self.interactive,
        };
        if self.interactive {
            signals::install_interactive_handlers();
        }

        let mut parser = Parser::from_source(&mut input);
        loop {
            match parser.next_command() {
                Ok(Some(list)) => {
                    let flow = match support::check(&list, parser.text()) {
                        Ok(()) => exec::list(self, &list),
                        Err(err) => {
                            self.line = err.line;
                            self.reject(err)
                        }
                    };
                    match flow {
                        Flow::Continue => {}
                        Flow::Interrupted => parser.discard_rest(),
                        Flow::Exit(status) => return status,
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
                        message::error(format_args!(
                            "cannot read standard input: {}",
                            describe(&err)
                        ));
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

    /// エラーを出す。対話でなければ、どこで起きたかがわかるように、行番号を付ける。
    pub fn error(&self, text: impl Display) {
        match self.interactive {
            true => message::error(text),
            false => message::error(format_args!("line {}: {text}", self.line)),
        }
    }

    /// 続けてはいけない誤りのあと、どうするか。対話でなければ終わり、対話なら、残りを
    /// やめて新しい入力を待つ(XCU 2.8.1)。
    pub fn fatal(&mut self, status: u8) -> Flow {
        self.last_status = status;
        match self.interactive {
            true => Flow::Interrupted,
            false => Flow::Exit(status),
        }
    }

    /// 正しく実行できないコマンドを断る。
    ///
    /// 構文が間違っていると、続きの行は、断ったコマンドの一部かもしれない。単独で実行
    /// すると危ないので、対話でなければ終わり、対話なら、貼り付けなどですでに届いている
    /// 行を捨てる。
    fn reject(&mut self, message: impl Display) -> Flow {
        self.error(message);
        if self.interactive {
            input::discard_typed_lines();
        }
        self.fatal(2)
    }
}

/// パーサに標準入力の行を渡す。対話なら、読む前にプロンプトを出す。
struct StandardInput {
    reader: LineReader<Stdin>,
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
