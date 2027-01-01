#![cfg_attr(not(test), no_main)]

mod builtins;
mod characters;
mod exec;
mod expand;
mod fd;
mod here_doc;
mod input;
mod message;
// 次のコミットで、`${x%word}` が使う。
#[cfg_attr(not(test), expect(dead_code))]
mod pattern;
mod process;
mod quote;
mod redirect;
mod search;
mod shell;
mod signals;
mod split;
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
    let argument = |i: c_int| {
        // SAFETY: argv には、ヌル文字で終わる文字列が argc 個ある。
        let argument = (i < argc).then(|| unsafe { CStr::from_ptr(*argv.add(i as usize)) });
        argument.map(|argument| OsStr::from_bytes(argument.to_bytes()))
    };
    // スクリプトファイルや `-c` は未対応。黙って無視せずに知らせる。
    if let Some(argument) = argument(1) {
        let argument = message::name(argument);
        message::error(format_args!("{argument}: arguments are not supported yet"));
        return 2;
    }
    let name = argument(0).unwrap_or(OsStr::new("hermish"));
    shell::Shell::new(name.to_owned()).run().into()
}
