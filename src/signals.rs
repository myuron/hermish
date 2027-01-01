//! 対話シェルのシグナル処理。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::{io, mem, ptr};

/// 最後に忘れてから、SIGINT が届いたか。
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// 対話のとき、ハンドラを置くシグナル。
const HANDLED: [libc::c_int; 3] = [libc::SIGINT, libc::SIGQUIT, libc::SIGTERM];

/// `HANDLED` にハンドラを置いたか。
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// ハンドラを置く前は無視していたシグナル。`HANDLED` の何番目かを、ビットで表す。
static INHERITED_IGNORED: AtomicUsize = AtomicUsize::new(0);

extern "C" fn on_interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

extern "C" fn do_nothing(_: libc::c_int) {}

/// 子プロセスを待てるようにする。
///
/// 親が SIGCHLD を無視していると、その設定を受け継ぐ。そのままでは、子プロセスが終わる
/// とすぐに消え、終了ステータスを受け取れない。
pub fn allow_waiting() {
    // SAFETY: 既定の動作に戻すだけで、ハンドラは置かない。
    unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) };
}

/// `write` がファイルの大きさの制限を超えても、シェルを終わらせず、エラーにする。
pub fn without_size_signal<T>(write: impl FnOnce() -> T) -> T {
    // SAFETY: 無視するようにして、元の設定に戻すだけ。ハンドラは置かない。
    let old = unsafe { libc::signal(libc::SIGXFSZ, libc::SIG_IGN) };
    let result = write();
    // SAFETY: 上と同じ。
    unsafe { libc::signal(libc::SIGXFSZ, old) };
    result
}

/// Ctrl-C などで、実行中のコマンドだけが止まり、シェルは残るようにする。
///
/// `SIG_IGN` にすると子プロセスも無視するようになる。ハンドラなら exec のときに
/// 既定の動作へ戻るので、ほぼ何もしないハンドラを置く。
pub fn install_interactive_handlers() {
    // SIGINT は read を中断させ、入力中の行を捨てて新しいプロンプトを出す。
    let interrupt = handle(libc::SIGINT, on_interrupt, 0);
    // POSIX の sh は、対話のとき SIGQUIT と SIGTERM で終わらない。
    let quit = handle(libc::SIGQUIT, do_nothing, libc::SA_RESTART);
    let terminate = handle(libc::SIGTERM, do_nothing, libc::SA_RESTART);

    let old = [interrupt, quit, terminate];
    let ignored = (0..old.len()).filter(|&i| old[i] == libc::SIG_IGN);
    let bits = ignored.fold(0, |bits, i| bits | 1 << i);
    INHERITED_IGNORED.store(bits, Ordering::Relaxed);
    INSTALLED.store(true, Ordering::Relaxed);
}

/// シェルが始まる前は無視していたのに、`posix_spawn` では既定の動作に戻ってしまう
/// シグナルがあるか。コマンドには、受け継いだ設定を渡す(XCU 2.11)。
pub fn spawn_would_reset() -> bool {
    INHERITED_IGNORED.load(Ordering::Relaxed) != 0
}

/// `fork` した子プロセスで、シグナルの設定を、シェルが始まったときのものに戻す。
pub fn restore_inherited() {
    if !INSTALLED.load(Ordering::Relaxed) {
        return;
    }
    let ignored = INHERITED_IGNORED.load(Ordering::Relaxed);
    for (i, signal) in HANDLED.into_iter().enumerate() {
        let action = match ignored & 1 << i {
            0 => libc::SIG_DFL,
            _ => libc::SIG_IGN,
        };
        // SAFETY: 既定の動作か無視にするだけで、ハンドラは置かない。
        unsafe { libc::signal(signal, action) };
    }
    INSTALLED.store(false, Ordering::Relaxed);
    INHERITED_IGNORED.store(0, Ordering::Relaxed);
}

/// 破棄するまで、ハンドラを置いたシグナルを届かないようにする。
pub struct Held {
    original: Option<libc::sigset_t>,
}

pub fn hold() -> Held {
    if !INSTALLED.load(Ordering::Relaxed) {
        return Held { original: None };
    }
    // SAFETY: sigset_t はゼロで初期化してよく、渡すポインタはすべて有効。
    unsafe {
        let mut signals: libc::sigset_t = mem::zeroed();
        let mut original: libc::sigset_t = mem::zeroed();
        libc::sigemptyset(&mut signals);
        for signal in HANDLED {
            libc::sigaddset(&mut signals, signal);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &signals, &mut original);
        Held {
            original: Some(original),
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(original) = &self.original {
            // SAFETY: `hold` で受け取った設定に戻すだけ。
            unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, original, ptr::null_mut()) };
        }
    }
}

/// ハンドラを置き、それまでの設定を返す。
fn handle(
    signal: libc::c_int,
    handler: extern "C" fn(libc::c_int),
    flags: libc::c_int,
) -> libc::sighandler_t {
    // SAFETY: sigaction はゼロで初期化してよい構造体。ハンドラは何もしないか、
    // アトミック変数に書くだけなので、どの時点で呼ばれても安全。
    unsafe {
        let mut action: libc::sigaction = mem::zeroed();
        action.sa_sigaction = handler as libc::sighandler_t;
        action.sa_flags = flags;
        libc::sigemptyset(&mut action.sa_mask);
        let mut old: libc::sigaction = mem::zeroed();
        libc::sigaction(signal, &action, &mut old);
        old.sa_sigaction
    }
}

/// 最後に忘れてから、SIGINT が届いたか。対話でないときは、いつも `false`。
pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

/// 届いた SIGINT を、あとのコマンドや入力への Ctrl-C と取り違えないように忘れる。
pub fn forget_interrupt() {
    INTERRUPTED.store(false, Ordering::Relaxed);
}

/// 標準入力が読めるようになるまで待つ。その前に SIGINT が届いたら `false` を返す。
///
/// いきなり read すると、その直前に届いた SIGINT を取りこぼして待ち続ける。SIGINT を
/// 止めてから確認し、pselect が待つ間だけ受け取ることで、そのすき間をなくす。
pub fn wait_for_input() -> io::Result<bool> {
    // SAFETY: sigset_t と fd_set はゼロで初期化してよく、渡すポインタはすべて有効。
    unsafe {
        let mut interrupt: libc::sigset_t = mem::zeroed();
        let mut original: libc::sigset_t = mem::zeroed();
        libc::sigemptyset(&mut interrupt);
        libc::sigaddset(&mut interrupt, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &interrupt, &mut original);

        let result = loop {
            if INTERRUPTED.swap(false, Ordering::Relaxed) {
                break Ok(false);
            }
            let mut stdin: libc::fd_set = mem::zeroed();
            libc::FD_SET(libc::STDIN_FILENO, &mut stdin);
            let ready = libc::pselect(
                libc::STDIN_FILENO + 1,
                &mut stdin,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
                &original,
            );
            if ready >= 0 {
                break Ok(true);
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                break Err(err);
            }
        };

        libc::pthread_sigmask(libc::SIG_SETMASK, &original, ptr::null_mut());
        result
    }
}
