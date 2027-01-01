//! 位置パラメータを変える組み込みコマンド。`set` と `shift`。

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;

use super::{Flow, finish, write};
use crate::shell::Shell;
use crate::{message, quote};

/// `set [--] [arg...]`。引数がなければ、変数の一覧を出す。
pub fn set(shell: &mut Shell, args: &[OsString]) -> Flow {
    let result = match args {
        [] => list(shell),
        [dashes, args @ ..] if dashes == "--" => {
            shell.positional = args.to_vec().into();
            Ok(())
        }
        [option, ..] if is_option(option) => Err(format!(
            "{}: options are not supported yet",
            message::name(option)
        )),
        args => {
            shell.positional = args.to_vec().into();
            Ok(())
        }
    };
    finish(shell, "set", result)
}

/// `set` の最初の引数が、まだないオプションか。
pub fn is_option(arg: &OsStr) -> bool {
    arg != "--" && matches!(arg.as_bytes(), [b'-' | b'+', ..])
}

fn list(shell: &Shell) -> Result<(), String> {
    let mut output = Vec::new();
    for (name, variable) in shell.variables.iter() {
        if let Some(value) = &variable.value {
            output.extend_from_slice(name.as_bytes());
            output.push(b'=');
            quote::append(value, &mut output);
            output.push(b'\n');
        }
    }
    write(&output)
}

/// `shift [n]`
pub fn shift(shell: &mut Shell, args: &[OsString]) -> Flow {
    let count = match args {
        [] => Ok(1),
        [count] => {
            let number = count
                .to_str()
                .filter(|n| n.bytes().all(|b| b.is_ascii_digit()));
            number
                .and_then(|n| n.parse().ok())
                .ok_or_else(|| format!("{}: not a valid number", message::name(count)))
        }
        _ => Err("too many arguments".into()),
    };
    let result = match count {
        Ok(count) if count > shell.positional.len() => {
            // ここで終わるかどうかは、規格では決まっていない。bash と同じく続ける。
            shell.error("shift: not enough positional parameters");
            shell.last_status = 1;
            return Flow::Continue;
        }
        Ok(count) => {
            shell.positional.drain(..count);
            Ok(())
        }
        Err(message) => Err(message),
    };
    finish(shell, "shift", result)
}
