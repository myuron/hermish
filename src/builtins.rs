//! 組み込みコマンド。シェル自身の状態を変えるので、子プロセスにはできない。

mod export;
pub mod set;

use std::env;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use crate::fd;
use crate::message::{self, describe};
use crate::shell::Shell;
use crate::variables::{ReadOnly, Variables};

/// コマンドのあと、どうするか。
pub enum Flow {
    /// 次のコマンドへ進む。
    Continue,
    /// 読んであるコマンドの残りをやめて、新しい入力を待つ。対話のときだけ使う。
    Interrupted,
    /// シェルを終える。
    Exit(u8),
}

#[derive(Clone, Copy)]
pub struct Builtin {
    /// 引数には、コマンド名を含まない。
    pub run: fn(&mut Shell, &[OsString]) -> Flow,
    /// 特殊組み込み(XCU 2.15)か。エラーの扱いなどが、ほかのコマンドと違う。
    pub special: bool,
}

pub fn find(name: &OsStr) -> Option<Builtin> {
    let (run, special): (fn(&mut Shell, &[OsString]) -> Flow, _) = match name.as_bytes() {
        b"cd" => (cd, false),
        b"exit" => (exit, true),
        b"export" => (export::export, true),
        b":" => (colon, true),
        b"readonly" => (export::readonly, true),
        b"set" => (set::set, true),
        b"shift" => (set::shift, true),
        b"unset" => (export::unset, true),
        _ => return None,
    };
    Some(Builtin { run, special })
}

/// POSIX にあるが、まだ実装していない組み込みか。
///
/// `eval` や `umask 077` を「見つからないコマンド」として流すと、効かないまま続きを
/// 実行してしまうので、未対応の構文と同じように扱う。`kill` のように、外部コマンドで
/// 足りるものは含めない。
pub fn is_unsupported(name: &OsStr) -> bool {
    matches!(
        name.as_bytes(),
        // 特殊組み込み(XCU 2.15)。
        b"."
            | b"break"
            | b"continue"
            | b"eval"
            | b"exec"
            | b"return"
            | b"times"
            | b"trap"
            // シェル自身の状態を読み書きする組み込み(XCU 1.7)。
            | b"alias"
            | b"bg"
            | b"command"
            | b"fc"
            | b"fg"
            | b"getopts"
            | b"hash"
            | b"jobs"
            | b"read"
            | b"type"
            | b"ulimit"
            | b"umask"
            | b"unalias"
            | b"wait"
    )
}

/// 特殊組み込みの結果。失敗なら、対話でないシェルは終わる(XCU 2.8.1)。
fn finish(shell: &mut Shell, name: &str, result: Result<(), String>) -> Flow {
    match result {
        Ok(()) => {
            shell.last_status = 0;
            Flow::Continue
        }
        Err(message) => {
            shell.error(format_args!("{name}: {message}"));
            shell.fatal(2)
        }
    }
}

/// 先頭のオプションを読み、その文字と、残りの引数を返す(XBD 12.2)。
fn options<'a>(args: &'a [OsString], known: &[u8]) -> Result<(Vec<u8>, &'a [OsString]), String> {
    let mut flags = Vec::new();
    for (i, arg) in args.iter().enumerate() {
        match arg.as_bytes() {
            b"--" => return Ok((flags, &args[i + 1..])),
            [b'-', letters @ ..] if !letters.is_empty() => {
                if !letters.iter().all(|letter| known.contains(letter)) {
                    return Err(format!("{}: unknown option", message::name(arg)));
                }
                flags.extend_from_slice(letters);
            }
            _ => return Ok((flags, &args[i..])),
        }
    }
    Ok((flags, &[]))
}

/// 標準出力に書く。
fn write(output: &[u8]) -> Result<(), String> {
    fd::write_all(libc::STDOUT_FILENO, output)
        .map_err(|err| format!("write error: {}", describe(&err)))
}

/// 何もしない。引数の展開や、リダイレクト、代入のために使う。
fn colon(shell: &mut Shell, _: &[OsString]) -> Flow {
    shell.last_status = 0;
    Flow::Continue
}

/// `exit [n]`。n を省くと、直前のコマンドの終了ステータスで終わる。
fn exit(shell: &mut Shell, args: &[OsString]) -> Flow {
    match args {
        [] => Flow::Exit(shell.last_status),
        [status] => match status.to_str().and_then(|s| s.parse::<i64>().ok()) {
            Some(status) => Flow::Exit((status & 0xff) as u8),
            None => {
                shell.error(format_args!(
                    "exit: {}: numeric argument required",
                    status.display()
                ));
                shell.fatal(2)
            }
        },
        _ => {
            shell.error("exit: too many arguments");
            shell.fatal(2)
        }
    }
}

/// `cd [--] [dir]` と `cd -`。
fn cd(shell: &mut Shell, args: &[OsString]) -> Flow {
    shell.last_status = match change_dir(shell, args) {
        Ok(()) => 0,
        Err(message) => {
            shell.error(format_args!("cd: {message}"));
            1
        }
    };
    Flow::Continue
}

fn change_dir(shell: &mut Shell, args: &[OsString]) -> Result<(), String> {
    let variable = |name: &str| {
        shell
            .variables
            .get(name)
            .filter(|value| !value.is_empty())
            .map(OsStr::to_owned)
            .ok_or_else(|| format!("{name} not set"))
    };
    let args = match args {
        [dashes, args @ ..] if dashes == "--" => args,
        args => args,
    };
    let (target, print) = match args {
        [] => (variable("HOME")?, false),
        [dir] if dir == "-" => (variable("OLDPWD")?, true),
        [dir] if dir.as_bytes().starts_with(b"-") => {
            return Err(format!("{}: options are not supported yet", dir.display()));
        }
        // 別の場所を探さずに移動すると、間違った場所に入るかもしれない。
        [dir] if searches_cdpath(dir) && variable("CDPATH").is_ok() => {
            return Err("CDPATH is not supported yet".into());
        }
        [dir] => (dir.clone(), false),
        _ => return Err("too many arguments".into()),
    };

    let fail = |err: io::Error| format!("{}: {}", target.display(), describe(&err));
    let target_path = Path::new(&target);
    let old = logical_cwd(shell);
    let base = match &old {
        Ok(old) => old,
        // 絶対パスなら、現在地がわからなくても移動できる。
        Err(_) if target_path.is_absolute() => Path::new("/"),
        Err(err) => return Err(format!("cannot find the current directory: {err}")),
    };
    let new = resolve(base, target_path).map_err(fail)?;
    env::set_current_dir(&new).map_err(fail)?;

    let variables = &mut shell.variables;
    let old = match old {
        Ok(old) => set_exported(variables, "OLDPWD", old.into_os_string().into_vec()),
        Err(_) => variables.unset("OLDPWD"),
    };
    let new = new.into_os_string().into_vec();
    let pwd = set_exported(variables, "PWD", new.clone());
    // 移動は済んでいるので、片方を変えられなくても、もう片方は変えておく。
    old.and(pwd).map_err(|err| err.to_string())?;

    // 移動は済んでいても、出力できなければ失敗にする。dash と bash も同じ。
    if print {
        let mut line = new;
        line.push(b'\n');
        write(&line)?;
    }
    Ok(())
}

/// `cd` が CDPATH から探す名前か。`/`、`.`、`..` で始まるものは探さない。
fn searches_cdpath(dir: &OsStr) -> bool {
    !matches!(
        dir.as_bytes().split(|&byte| byte == b'/').next(),
        Some(b"" | b"." | b"..")
    )
}

fn set_exported(variables: &mut Variables, name: &str, value: Vec<u8>) -> Result<(), ReadOnly> {
    variables.set(name, value)?;
    variables.export(name);
    Ok(())
}

/// 現在のディレクトリを、たどってきたシンボリックリンクを残した形で返す。
///
/// PWD が本当に現在地を指していれば使い、そうでなければ OS に聞く。現在地が削除されて
/// いると OS も答えられないので、そのときは最後にわかっていた場所として PWD を使う。
pub fn logical_cwd(shell: &Shell) -> io::Result<PathBuf> {
    let pwd = shell
        .variables
        .get("PWD")
        .map(Path::new)
        .filter(|pwd| is_clean(pwd));
    if let Some(pwd) = pwd
        && let (Ok(pwd_dir), Ok(here)) = (pwd.metadata(), Path::new(".").metadata())
        && (pwd_dir.dev(), pwd_dir.ino()) == (here.dev(), here.ino())
    {
        return Ok(pwd.to_owned());
    }
    env::current_dir().or_else(|err| pwd.map(Path::to_owned).ok_or(err))
}

/// 絶対パスで、`.` や `..` を含まないか。
fn is_clean(path: &Path) -> bool {
    path.is_absolute()
        && path
            .as_os_str()
            .as_bytes()
            .split(|&byte| byte == b'/')
            .all(|part| part != b"." && part != b"..")
}

/// `cwd` から見た `target` を、`.` と `..` を含まない絶対パスにする。
///
/// `..` は文字の上で1つ戻る(POSIX の `cd -L`)。リンク先へ入って `cd ..` すると、
/// リンク先の親ではなく、リンクのあった場所へ戻る。
fn resolve(cwd: &Path, target: &Path) -> io::Result<PathBuf> {
    if target.as_os_str().is_empty() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let mut path = PathBuf::new();
    for component in cwd.join(target).components() {
        match component {
            Component::ParentDir => {
                // `cd missing/..` を成功させない。
                if !path.metadata()?.is_dir() {
                    return Err(io::ErrorKind::NotADirectory.into());
                }
                path.pop();
            }
            Component::CurDir => {}
            other => path.push(other),
        }
    }
    Ok(path)
}
