# CLAUDE.md

開発環境は Nix flake で管理する。道具の追加や変更は `flake.nix` で行う。

コミットメッセージは [Conventional Commits](https://www.conventionalcommits.org/ja/v1.0.0/) に準拠する。

コミットは論理的な単位に分ける。1つのコミットには1つのまとまった変更とそのテストを入れ、それぞれの時点でビルドとテストが通るようにする。
