//! システムに登録されている利用者。

use std::ffi::{CStr, CString, OsStr, OsString};
use std::os::unix::ffi::OsStrExt;

/// ログイン名が `name` の利用者の、ホームディレクトリ。
pub fn home(name: &[u8]) -> Option<OsString> {
    let name = CString::new(name).ok()?;
    // SAFETY: `name` はヌル文字で終わる。返った場所は、次に呼ぶまで変わらず、シェルは
    // スレッドを作らないので、写すまでの間にほかから呼ばれることはない。
    let home = unsafe {
        let user = libc::getpwnam(name.as_ptr()).as_ref()?;
        CStr::from_ptr(user.pw_dir)
    };
    Some(OsStr::from_bytes(home.to_bytes()).to_owned())
}
