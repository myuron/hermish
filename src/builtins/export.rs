//! 変数の属性を変える組み込みコマンド。`export`、`readonly`、`unset`。

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;

use hermish::syntax::is_name;

use super::{Flow, finish, options, write};
use crate::shell::Shell;
use crate::variables::{Variable, Variables};
use crate::{message, quote};

pub fn export(shell: &mut Shell, args: &[OsString]) -> Flow {
    let result = attribute(shell, args, "export", Variables::export, |v| v.exported);
    finish(shell, "export", result)
}

pub fn readonly(shell: &mut Shell, args: &[OsString]) -> Flow {
    let apply = Variables::make_read_only;
    let result = attribute(shell, args, "readonly", apply, |v| v.read_only);
    finish(shell, "readonly", result)
}

/// `export name[=value]...` と `export -p`。`readonly` も同じ形。
fn attribute(
    shell: &mut Shell,
    args: &[OsString],
    command: &str,
    apply: fn(&mut Variables, &str),
    has: fn(&Variable) -> bool,
) -> Result<(), String> {
    let (flags, operands) = options(args, b"p")?;
    if !flags.is_empty() && !operands.is_empty() {
        return Err("-p: too many arguments".into());
    }
    // 何も指定しないときの動きは、規格では決まっていない。
    if operands.is_empty() {
        let mut output = Vec::new();
        for (name, variable) in shell.variables.iter().filter(|(_, v)| has(v)) {
            output.extend_from_slice(format!("{command} {name}").as_bytes());
            if let Some(value) = &variable.value {
                output.push(b'=');
                quote::append(value, &mut output);
            }
            output.push(b'\n');
        }
        return write(&output);
    }

    for operand in operands {
        let bytes = operand.as_bytes();
        let equals = bytes.iter().position(|&byte| byte == b'=');
        let name = name(OsStr::from_bytes(&bytes[..equals.unwrap_or(bytes.len())]))?;
        if let Some(equals) = equals {
            let value = bytes[equals + 1..].to_vec();
            shell
                .variables
                .set(name, value)
                .map_err(|err| err.to_string())?;
        }
        apply(&mut shell.variables, name);
    }
    Ok(())
}

/// `unset [-v] name...` と `unset -f name...`。設定されていないものを指定してもよい。
pub fn unset(shell: &mut Shell, args: &[OsString]) -> Flow {
    let result = unset_each(shell, args);
    finish(shell, "unset", result)
}

fn unset_each(shell: &mut Shell, args: &[OsString]) -> Result<(), String> {
    let (flags, operands) = options(args, b"fv")?;
    let functions = flags.contains(&b'f');
    if functions && flags.contains(&b'v') {
        return Err("-f and -v cannot be used together".into());
    }
    for operand in operands {
        let name = name(operand)?;
        // 関数はまだ定義できないので、`-f` で消すものもない。
        if !functions {
            shell.variables.unset(name).map_err(|err| err.to_string())?;
        }
    }
    Ok(())
}

fn name(operand: &OsStr) -> Result<&str, String> {
    operand
        .to_str()
        .filter(|name| is_name(name.as_bytes()))
        .ok_or_else(|| format!("{}: not a valid name", message::name(operand)))
}
