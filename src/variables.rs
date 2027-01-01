//! シェル変数(XCU 2.5.3)。

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::ffi::{CString, OsStr, OsString};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::rc::Rc;

use hermish::syntax::is_name;

/// すべての変数。
#[derive(Default)]
pub struct Variables {
    /// 名前の順に並ぶ。`set` などの出力は、この順にする。
    variables: BTreeMap<String, Variable>,
    /// 名前として正しくない環境変数。シェルからは使えないが、コマンドにはそのまま渡す。
    others: Vec<CString>,
    /// コマンドに渡す環境変数。変わるまでは、作ったものを使い回す。
    environment: OnceCell<Environment>,
}

/// `名前=値` の並び。
pub type Environment = Rc<Vec<CString>>;

#[derive(Default)]
struct Variable {
    value: Vec<u8>,
    /// コマンドの環境変数にするか。
    exported: bool,
}

impl Variables {
    /// 環境変数から始める。受け継いだ変数は、コマンドにも渡す。
    pub fn from_environment(environment: impl Iterator<Item = (OsString, OsString)>) -> Self {
        let mut variables = Variables::default();
        for (name, value) in environment {
            match name.to_str().filter(|name| is_name(name.as_bytes())) {
                Some(name) => variables.export(name, value.into_vec()),
                None => {
                    let entry = entry(name.as_bytes(), value.as_bytes());
                    variables.others.extend(entry);
                }
            }
        }
        variables
    }

    /// 値。未設定なら `None`。
    pub fn get(&self, name: &str) -> Option<&OsStr> {
        let variable = self.variables.get(name)?;
        Some(OsStr::from_bytes(&variable.value))
    }

    /// 代入し、コマンドの環境変数にする。
    pub fn export(&mut self, name: &str, value: Vec<u8>) {
        self.environment.take();
        let variable = Variable {
            value,
            exported: true,
        };
        self.variables.insert(name.into(), variable);
    }

    pub fn unset(&mut self, name: &str) {
        self.environment.take();
        self.variables.remove(name);
    }

    /// コマンドに渡す環境変数。
    pub fn environment(&self) -> io::Result<Environment> {
        if let Some(environment) = self.environment.get() {
            return Ok(Rc::clone(environment));
        }
        let exported = self.variables.iter().filter(|(_, v)| v.exported);
        let entries = exported.map(|(name, variable)| entry(name.as_bytes(), &variable.value));
        let others = self.others.iter().cloned().map(Ok);
        let environment = Rc::new(entries.chain(others).collect::<io::Result<_>>()?);
        Ok(Rc::clone(self.environment.get_or_init(|| environment)))
    }
}

/// `名前=値`。ヌル文字を含む値は、渡せないのでエラーになる。
fn entry(name: &[u8], value: &[u8]) -> io::Result<CString> {
    Ok(CString::new([name, b"=", value].concat())?)
}
