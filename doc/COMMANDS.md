# ユーザーコマンドの使い方 (commands.json)

最終更新: 2026-12-25 (レシピ集を統合。`extensions` / `submenu` / `shell` の説明を今の動きに合わせて修正)

右クリックメニュー (行 / 背景) と右ボタンドラッグのメニューに、**好きな外部コマンド**を追加できる。
FastFiler の拡張はこの仕組みに一本化している ([ADR 0003](./ADR.md))。

## 始め方

```
%APPDATA%\FastFiler\commands\commands.json
```

1. 設定画面の「ユーザーコマンドのフォルダを開く」で、上のフォルダを開く (初めて使うときに作られる)
2. 中にある `commands.json.sample` を、`commands.json` という名前でコピーする
3. **`//` で始まる行をすべて消してから**編集する (JSON ではコメントが使えない)

保存すると、次にメニューを開いたときから反映される (再起動は不要)。
パスの `\` は、JSON では `\\` と書く。空白を含むパスもそのまま書いてよい (引数は自動で引用符に囲まれる)。

```json
[
  {
    "id": "vscode-open",
    "label": "VSCode で開く",
    "exec": "code",
    "args": ["{path}"],
    "when": "selection"
  }
]
```

## フィールド

| キー | 必須 | 説明 |
|---|---|---|
| `id` | ✅ | 重複しない名前 (英数字とハイフンを推奨) |
| `label` | ✅ | メニューに表示する名前 |
| `exec` | ✅ | 起動するもの。フルパスか、PATH にある名前 (`code` のような `.cmd` も可) |
| `args` | | 引数の配列。`"{paths}"` だけの引数は、選んだ件数分の引数に分かれる。置き換えて空になった引数は除く |
| `cwd` | | 作業フォルダ。省くと表示中のフォルダ |
| `when` | | どのメニューに出すか (下の表)。省くと `"any"` |
| `extensions` | | `"when": "file"` のときだけ効く絞り込み。右クリックしたファイルの拡張子がこの中にあれば出す (例 `["jpg", "png"]`)。先頭の `.` は付けない。大文字と小文字は区別しない |
| `submenu` | | サブメニューに畳む (下の「サブメニュー」) |
| `shell` | | `true` で、`cmd /c` を通して**窓を出さずに**起動する |
| `hidden` | | `true` でメニューに出さない (一時的に止めたいとき) |
| `icon` | | 書いても使われない |

### when の値

| 値 | 出る場所 |
|---|---|
| `"file"` | ファイルの行 |
| `"folder"` (`"dir"` も同じ) | フォルダの行 |
| `"selection"` | 行 (ファイルとフォルダの両方) |
| `"background"` | 一覧の何もないところと、フッタ |
| `"drop"` | 右ボタンでドラッグして落としたときのメニュー |
| `"any"` | 行と背景の両方 |

### プレースホルダ

`exec` / `args` / `cwd` の中で使える。例は `C:\work\report.xlsx` を選んでいるとき。

| 書き方 | 置き換わる内容 | 例 |
|---|---|---|
| `{path}` | 選択 1 件目のフルパス | `C:\work\report.xlsx` |
| `{paths}` | 選択した全部 | `C:\work\a.txt` `C:\work\b.txt` … |
| `{name}` | ファイル名 | `report.xlsx` |
| `{stem}` | 拡張子を除いた名前 | `report` |
| `{ext}` | 拡張子 (`.` 付き) | `.xlsx` |
| `{parent}` | 入っているフォルダ | `C:\work` |
| `{cwd}` | 表示中のフォルダ | `C:\work` |
| `{count}` | 選択した件数 | `1` |

- 背景のメニューでは何も選んでいない扱いになり、`{path}` などは空になる。`{cwd}` を使う。
- `"drop"` では、`{path}` / `{paths}` がドラッグした項目、`{cwd}` が落とした先になる。

### サブメニュー

同じ `submenu` を書いたコマンドが、1 つの `▸` にまとまる。`"ツール/圧縮"` のように `/` で区切ると、
最大 3 階層まで重ねられる。

```json
[
  { "id": "vscode-open", "label": "ファイルを開く", "exec": "code", "args": ["{path}"], "when": "selection",  "submenu": "VSCode" },
  { "id": "vscode-here", "label": "ここで開く",     "exec": "code", "args": ["{cwd}"],  "when": "background", "submenu": "VSCode" }
]
```

- 並びは書いた順。1 つのメニューやサブメニューに出るのは、先頭から 50 件まで。
- 右ボタンドラッグのメニュー (`"drop"`) では畳まれず、そのまま並ぶ。

## レシピ集

そのまま貼って使える。入れていないアプリの行は消し、場所が違うものは `exec` を直す。

```json
[
  { "id": "vscode-open",     "label": "VSCode で開く",              "exec": "code",           "args": ["{path}"], "when": "selection" },
  { "id": "notepad-open",    "label": "メモ帳で開く",               "exec": "notepad.exe",    "args": ["{path}"], "when": "file" },
  { "id": "explorer-folder", "label": "エクスプローラで開く",       "exec": "explorer.exe",   "args": ["{path}"], "when": "folder" },
  { "id": "explorer-reveal", "label": "エクスプローラで場所を表示", "exec": "explorer.exe",   "args": ["/select,{path}"], "when": "file" },
  { "id": "copy-fullpath",   "label": "フルパスをコピー",           "exec": "powershell.exe", "args": ["-NoProfile", "-Command", "Set-Clipboard -Value '{path}'"], "when": "selection", "shell": true },
  { "id": "sha256",          "label": "SHA-256 を表示",             "exec": "powershell.exe", "args": ["-NoExit", "-Command", "Get-FileHash -Algorithm SHA256 -LiteralPath '{path}'"], "when": "file" },

  { "id": "vscode-here",     "label": "ここを VSCode で開く",       "exec": "code",           "args": ["{cwd}"], "when": "background" },
  { "id": "explorer-here",   "label": "ここをエクスプローラで開く", "exec": "explorer.exe",   "args": ["{cwd}"], "when": "background" },
  { "id": "claude-here",     "label": "ここで Claude Code",         "exec": "wt.exe",         "args": ["-d", "{cwd}", "cmd", "/k", "claude"], "when": "background" },
  { "id": "terminal-here",   "label": "ここでターミナル",           "exec": "wt.exe",         "args": ["-d", "{cwd}"], "when": "background" },
  { "id": "powershell-here", "label": "ここで PowerShell",          "exec": "powershell.exe", "args": ["-NoExit"], "when": "background" },
  { "id": "cmd-here",        "label": "ここで CMD",                 "exec": "cmd.exe",        "args": ["/k"], "when": "background" },
  { "id": "wsl-here",        "label": "ここで WSL",                 "exec": "wt.exe",         "args": ["-d", "{cwd}", "wsl.exe"], "when": "background" },
  { "id": "gitbash-here",    "label": "ここで Git Bash",            "exec": "C:\\Program Files\\Git\\git-bash.exe", "args": ["--cd={cwd}"], "when": "background" },

  { "id": "7z-compress",     "label": "7z で圧縮",                  "exec": "C:\\Program Files\\7-Zip\\7z.exe", "args": ["a", "{parent}\\{stem}.7z", "{paths}"], "when": "selection", "submenu": "圧縮" },
  { "id": "zip-compress",    "label": "ZIP で圧縮",                 "exec": "C:\\Program Files\\7-Zip\\7z.exe", "args": ["a", "-tzip", "{parent}\\{stem}.zip", "{paths}"], "when": "selection", "submenu": "圧縮" },
  { "id": "7z-extract",      "label": "書庫名のフォルダへ展開",     "exec": "C:\\Program Files\\7-Zip\\7z.exe", "args": ["x", "{path}", "-o{parent}\\{stem}", "-y"], "when": "file", "extensions": ["zip", "7z", "rar", "tar", "gz", "lzh"] },
  { "id": "7z-drop",         "label": "ここに 7z で圧縮",           "exec": "C:\\Program Files\\7-Zip\\7z.exe", "args": ["a", "{cwd}\\{stem}.7z", "{paths}"], "when": "drop" },
  { "id": "zip-drop",        "label": "ここに ZIP で圧縮",          "exec": "C:\\Program Files\\7-Zip\\7z.exe", "args": ["a", "-tzip", "{cwd}\\{stem}.zip", "{paths}"], "when": "drop" },

  { "id": "honeyview",       "label": "Honeyview で開く",           "exec": "C:\\Program Files\\Honeyview\\Honeyview.exe", "args": ["{path}"], "when": "file", "extensions": ["jpg", "jpeg", "png", "gif", "webp", "bmp"] },
  { "id": "vlc",             "label": "VLC で再生",                 "exec": "C:\\Program Files\\VideoLAN\\VLC\\vlc.exe",   "args": ["{path}"], "when": "file", "extensions": ["mp4", "mkv", "avi", "mov", "mp3", "flac", "wav"] }
]
```

- 「ここで Claude Code」には、PATH に `claude` が要る。Windows Terminal が無ければ、
  `"exec": "powershell.exe", "args": ["-NoExit", "-Command", "claude"]` にする。
- 「フルパスをコピー」と「SHA-256 を表示」は、**名前に `'` を含むファイルには使わない**。
  PowerShell が `'` を文字列の終わりと読み、失敗するか、名前の続きを命令として実行してしまう。

## つまずいたら

| 症状 | 原因と対処 |
|---|---|
| コマンドが 1 つも出ない | `commands.json` の書き方に誤りがあると、知らせずに 0 件になる。コメントや余分な `,` が残っていないか確かめる |
| 黒い窓が一瞬出る | コンソール用に作られた起動役 (Zed の `bin\Zed.exe` など)。`"shell": true` を付けると出なくなる |
| PowerShell やターミナルの窓が出ない | `"shell": true` が付いている。外す |
| パイプ (`\|`) やリダイレクト (`>`) が動かない | `shell` を付けても使えない (全体を引用符で囲んで渡すため)。`powershell.exe` の `-Command` に書く |
| `C:\` のようなドライブ直下で「ここでターミナル」がうまく開かない | `{cwd}` の末尾の `\` が引用符とつながり、引数が崩れる。引数に `{cwd}` を使わない「ここで PowerShell」なら開ける |
| プロパティや、シェル拡張のメニューを出したい | プロパティは右クリックメニューの一番下にある。ほかは **Shift+右クリック** で Windows 標準のメニューを出す |

起動の順番は次のとおり。

1. 名前だけの `exec` は、PATH から実物を探す。表示中のフォルダは探さない (同じ名前の不審な exe を動かさないため)。
2. `"shell": true` か、実物が `.cmd` / `.bat` なら、`cmd /c` で窓を出さずに起動する。
3. それ以外は、エクスプローラと同じ方法 (`ShellExecuteW`) で起動する。失敗したら `cmd /c` で一度だけやり直す。

## 関連

- 操作全般: [USAGE.md](./USAGE.md) / キー割り当て: [HOTKEYS.md](./HOTKEYS.md)
- 拡張とシェルメニューの方針: [ADR 0003 / 0007](./ADR.md)
