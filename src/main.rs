mod builtins;
mod command;
mod exec;
mod input;
mod shell;
mod signals;

use std::process::ExitCode;

fn main() -> ExitCode {
    // スクリプトファイルや `-c` は未対応。黙って無視せずに知らせる。
    if let Some(arg) = std::env::args_os().nth(1) {
        eprintln!(
            "hermish: {}: arguments are not supported yet",
            arg.display()
        );
        return ExitCode::from(2);
    }
    ExitCode::from(shell::Shell::new().run())
}
