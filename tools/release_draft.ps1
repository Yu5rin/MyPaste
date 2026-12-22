# リリースの下書きを作る（手元の Windows で実行する）。
# 使い方: main の最新を取り出してから
#   powershell -ExecutionPolicy Bypass -File .\tools\release_draft.ps1
# タグを打って送り、ビルドして、EXE と本文を入れた下書きを作る。公開はしない。
$ErrorActionPreference = "Stop"
Set-Location (Split-Path -Parent $PSScriptRoot)

function Assert-Ok($what) {
    if ($LASTEXITCODE -ne 0) { throw "$what に失敗しました" }
}

if (git status --porcelain --untracked-files=no) { throw "コミットしていない変更があります" }
git fetch origin --tags
Assert-Ok "取得"
$head = git rev-parse HEAD
if ($head -ne (git rev-parse origin/main)) { throw "origin/main の最新を取り出してから実行してください" }

$match = Select-String -Path Cargo.toml -Pattern '^version = "([^"]+)"' | Select-Object -First 1
$tag = "v" + $match.Matches[0].Groups[1].Value

if (git tag --list $tag) {
    if ((git rev-list -n 1 $tag) -ne $head) { throw "タグ $tag が別のコミットに付いています" }
} else {
    git tag $tag
    Assert-Ok "タグの作成"
}
git push origin $tag
Assert-Ok "タグの送信"

cargo build --release
Assert-Ok "ビルド"

$exe = Get-Item target\release\Atai-paste.exe
$sha = (Get-FileHash $exe.FullName -Algorithm SHA256).Hash.ToLower()
$kb = "{0:0.0}" -f ($exe.Length / 1KB)
$notes = (Get-Content RELEASE_NOTES.md -Raw -Encoding utf8).TrimEnd()
$body = @(
    $notes
    ""
    "## ダウンロード"
    ""
    "| ファイル | サイズ | SHA256 |"
    "| --- | --- | --- |"
    "| Atai-paste.exe | $kb KB | ``$sha`` |"
    ""
    "インストールと更新の方法は [README](https://github.com/Yu5rin/MyPaste#インストール) をご覧ください。"
) -join "`n"
$bodyPath = Join-Path $PWD "target\release-body.md"
[IO.File]::WriteAllText($bodyPath, $body)

gh release create $tag $exe.FullName --draft --verify-tag --title $tag --notes-file $bodyPath
Assert-Ok "下書きの作成"
Write-Host "下書きを作りました。内容を確かめてから公開してください。"
