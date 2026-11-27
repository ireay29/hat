# Hat

**ハーネス？　そこは帽子でしょ。**

Hat は、Claude Code と Codex に渡す指示、Skill、Agent、MCP の設定を「帽子」にまとめる CLI です。プロジェクトで `hat use` を実行すると帽子が替わります。別の帽子を重ねるときは `hat fusion`、好きな一枚を外すときは `hat off` を使います。

## Hat をインストールする

[GitHub Releases](https://github.com/ireay29/hat/releases/tag/v0.1.0) から Apple Silicon Mac 用の `hat-0.1.0-macos-arm64.zip` をダウンロードして展開します。展開先のフォルダで次を実行してください。

```sh
mkdir -p "$HOME/.local/bin"
install -m 755 ./hat "$HOME/.local/bin/hat"
export PATH="$HOME/.local/bin:$PATH"
hat --version
```

`hat 0.1.0` と表示されたら準備完了です。新しいターミナルでも `hat` を使うには、上の `export PATH=...` の行をシェルの設定ファイル（zsh なら `~/.zshrc`）に追加します。

## 最初の帽子をかぶる

最初に、帽子のひな形を作ってこの端末に登録します。登録前に `~/.hat/my-hats/design/instructions/main.md` を編集すると、自分の指示を帽子に入れられます。

```sh
hat create design
hat check "$HOME/.hat/my-hats/design"
hat install "$HOME/.hat/my-hats/design"
```

次に、帽子を使いたいプロジェクトのフォルダに移動します。初めてかぶるときは、標準で Claude Code と Codex の両方が対象です。Codex だけで試す場合は、次のように対象を指定します。

```sh
hat use design --runtime codex --dry-run
hat use design --runtime codex
hat status
```

Codex で新しいチャットを開くと、帽子の指示を読み込めます。外すには、同じプロジェクトで `hat off design` を実行します。取り外し後の指示も新しいチャットで確認してください。

## ソースからビルドする

Rust と Cargo のある Mac では、リポジトリのルートでビルドできます。

```sh
cargo build --release --locked
./target/release/hat --help
```
