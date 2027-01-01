#![cfg_attr(not(test), no_main)]

mod builtins;
mod exec;
mod expand;
mod fd;
mod here_doc;
mod input;
mod message;
mod process;
mod quote;
mod redirect;
mod search;
mod shell;
mod signals;
mod support;
mod variables;

use std::ffi::{CStr, OsStr, c_char, c_int};
use std::os::unix::ffi::OsStrExt;

/// C の `main` を自分で定義する。
///
/// Rust の `main` は、始まる前に SIGPIPE を無視するようにし、閉じている標準入出力を
/// `/dev/null` で開く。シェルは、どちらも親から受け継いだまま、コマンドに渡さなければ
/// ならない(XCU 2.11、2.12)。
#[cfg_attr(not(test), unsafe(no_mangle))]
extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    // スクリプトファイルや `-c` は未対応。黙って無視せずに知らせる。
    if argc > 1 {
        // SAFETY: argv には、ヌル文字で終わる文字列が argc 個ある。
        let arg = unsafe { CStr::from_ptr(*argv.add(1)) };
        let arg = OsStr::from_bytes(arg.to_bytes()).display();
        message::error(format_args!("{arg}: arguments are not supported yet"));
        return 2;
    }
    shell::Shell::new().run().into()
}
