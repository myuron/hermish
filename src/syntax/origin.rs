use std::ops::Range;

/// 加工した文字列の位置から、元の入力の位置を求める表。
///
/// `` `...` `` の中身(`\` を外す)と `<<-` の本文(タブを除く)は、取り出した別の文字列
/// として解析する。それでも構文木の位置は、元の入力のものにする。
///
/// 中身は (加工後の位置, 元の位置) で、次の組まではずれが変わらない。空なら同じ位置。
/// エイリアスの置き換えを入れるときも、同じ表で元の位置に戻せる。
#[derive(Debug, Default)]
pub struct Origin(Vec<(usize, usize)>);

impl Origin {
    pub fn at(&self, offset: usize) -> usize {
        let next = self.0.partition_point(|&(from, _)| from <= offset);
        match next.checked_sub(1) {
            Some(i) => self.0[i].1 + (offset - self.0[i].0),
            None => offset,
        }
    }

    /// `parent` の表で表された文字列の `range` を、`to` の位置に写したことを記録する。
    /// `to` は、前に記録したどの位置よりも後ろでなければならない。
    pub fn copied(&mut self, parent: &Origin, range: Range<usize>, to: usize) {
        self.add(to, parent.at(range.start));
        let first = parent.0.partition_point(|&(from, _)| from <= range.start);
        for &(from, original) in &parent.0[first..] {
            if from >= range.end {
                break;
            }
            self.add(to + (from - range.start), original);
        }
    }

    fn add(&mut self, offset: usize, original: usize) {
        if self.0.is_empty() || self.at(offset) != original {
            self.0.push((offset, original));
        }
    }
}
