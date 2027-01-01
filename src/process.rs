//! 子プロセスを作り、終わるのを待つ。

use std::collections::HashMap;
use std::ffi::{CString, OsString, c_char};
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::{io, ptr};

/// 起動する準備ができた外部コマンド。
pub struct Image {
    path: CString,
    args: Vec<CString>,
    env: Vec<CString>,
}

impl Image {
    /// `args` は、コマンド名も含む。ヌル文字を含む引数は、渡せないのでエラーになる。
    pub fn new(
        path: PathBuf,
        args: Vec<OsString>,
        env: &HashMap<OsString, OsString>,
    ) -> io::Result<Self> {
        let env = env.iter().map(|(name, value)| {
            let mut entry = OsString::with_capacity(name.len() + value.len() + 2);
            entry.push(name);
            entry.push("=");
            entry.push(value);
            entry
        });
        Ok(Image {
            path: c_string(path.into())?,
            args: args.into_iter().map(c_string).collect::<io::Result<_>>()?,
            env: env.map(c_string).collect::<io::Result<_>>()?,
        })
    }

    /// 子プロセスとして起動し、プロセス番号を返す。
    ///
    /// `fork` はシェルのメモリの表を複製するので、シェルが大きくなるほど遅くなる。
    /// `posix_spawn` なら変わらない。シグナルの設定と、開いているファイル記述子は、
    /// どちらもシェルのものがそのまま引き継がれる。ハンドラを置いたシグナルは、既定の
    /// 動作に戻る。
    pub fn spawn(&self) -> io::Result<libc::pid_t> {
        let mut pid = 0;
        // SAFETY: どの文字列もヌル文字で、どの配列もヌルポインタで終わる。使わない
        // 引数はヌルポインタでよい。
        let error = unsafe {
            libc::posix_spawn(
                &mut pid,
                self.path.as_ptr(),
                ptr::null(),
                ptr::null(),
                pointers(&self.args).as_ptr(),
                pointers(&self.env).as_ptr(),
            )
        };
        match error {
            0 => Ok(pid),
            _ => Err(io::Error::from_raw_os_error(error)),
        }
    }
}

fn c_string(text: OsString) -> io::Result<CString> {
    Ok(CString::new(text.into_vec())?)
}

/// C の関数に渡す、ヌルポインタで終わる配列。`strings` より長く使わないこと。
fn pointers(strings: &[CString]) -> Vec<*mut c_char> {
    let pointers = strings.iter().map(|text| text.as_ptr().cast_mut());
    pointers.chain([ptr::null_mut()]).collect()
}

/// 終わったプロセスの状態。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    Exited(u8),
    Signaled(libc::c_int),
}

impl Ended {
    /// 終了ステータス。シグナルで終わったときは、128 にシグナル番号を足した値にする。
    pub fn status(self) -> u8 {
        match self {
            Ended::Exited(status) => status,
            Ended::Signaled(signal) => 128 + signal as u8,
        }
    }
}

/// 自分の子プロセスが終わるまで待つ。
pub fn wait(pid: libc::pid_t) -> Ended {
    let mut status = 0;
    // SAFETY: `status` は有効なポインタ。
    while unsafe { libc::waitpid(pid, &mut status, 0) } < 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            // 自分の子プロセスを1回だけ待つなら、起こらない。`wait` が知らないプロセス
            // に使う値(XCU 2.9.3.1)で表す。
            return Ended::Exited(127);
        }
    }
    match libc::WIFSIGNALED(status) {
        true => Ended::Signaled(libc::WTERMSIG(status)),
        false => Ended::Exited(libc::WEXITSTATUS(status) as u8),
    }
}
