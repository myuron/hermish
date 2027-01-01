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
    /// 1つのコマンドの間だけの代入。`variables` より優先し、環境変数にもなる。
    temporary: Vec<(String, Vec<u8>)>,
    /// 名前として正しくない環境変数。シェルからは使えないが、コマンドにはそのまま渡す。
    others: Vec<CString>,
    /// `temporary` を除いた、コマンドに渡す環境変数。変わるまでは、作ったものを使い回す。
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
                Some(name) => {
                    variables.set(name, value.into_vec());
                    variables.export(name);
                }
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
        let temporary = self.temporary.iter().find(|(n, _)| n == name);
        let value = match temporary {
            Some((_, value)) => value,
            None => &self.variables.get(name)?.value,
        };
        Some(OsStr::from_bytes(value))
    }

    /// 代入する。
    ///
    /// 一時的な代入をしている間でも、シェルの変数を変える。`x=1 cmd` の外から見える変更
    /// は、`cd` が変える `OLDPWD` のように、残さなければならないものだから。
    pub fn set(&mut self, name: &str, value: Vec<u8>) {
        if let Some((_, temporary)) = self.temporary.iter_mut().find(|(n, _)| n == name) {
            temporary.clone_from(&value);
        }
        let variable = match self.variables.get_mut(name) {
            Some(variable) => variable,
            None => self.variables.entry(name.into()).or_default(),
        };
        variable.value = value;
        if variable.exported {
            self.environment.take();
        }
    }

    /// 今ある変数を、コマンドの環境変数にする。
    pub fn export(&mut self, name: &str) {
        if let Some(variable) = self.variables.get_mut(name) {
            variable.exported = true;
            self.environment.take();
        }
    }

    /// [`Variables::end_temporary`] までの間だけ、代入して環境変数にする。
    pub fn set_temporarily(&mut self, name: &str, value: Vec<u8>) {
        self.temporary.retain(|(n, _)| n != name);
        self.temporary.push((name.into(), value));
    }

    pub fn end_temporary(&mut self) {
        self.temporary.clear();
    }

    pub fn unset(&mut self, name: &str) {
        self.temporary.retain(|(n, _)| n != name);
        self.environment.take();
        self.variables.remove(name);
    }

    /// コマンドに渡す環境変数。
    pub fn environment(&self) -> io::Result<Environment> {
        if !self.temporary.is_empty() {
            return self.build_environment();
        }
        if let Some(environment) = self.environment.get() {
            return Ok(Rc::clone(environment));
        }
        let environment = self.build_environment()?;
        Ok(Rc::clone(self.environment.get_or_init(|| environment)))
    }

    fn build_environment(&self) -> io::Result<Environment> {
        let is_temporary = |name: &str| self.temporary.iter().any(|(n, _)| n == name);
        let lasting = self.variables.iter();
        let exported = lasting.filter(|(name, v)| v.exported && !is_temporary(name));
        let entries = exported
            .map(|(name, variable)| (name, &variable.value))
            .chain(self.temporary.iter().map(|(name, value)| (name, value)))
            .map(|(name, value)| entry(name.as_bytes(), value));
        let others = self.others.iter().cloned().map(Ok);
        Ok(Rc::new(entries.chain(others).collect::<io::Result<_>>()?))
    }
}

/// `名前=値`。ヌル文字を含む値は、渡せないのでエラーになる。
fn entry(name: &[u8], value: &[u8]) -> io::Result<CString> {
    Ok(CString::new([name, b"=", value].concat())?)
}
