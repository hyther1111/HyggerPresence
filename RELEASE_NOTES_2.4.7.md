## What’s new in 2.4.7

- Passes each game's configured VNDB ID (`--vndb-id`) to `vn-wordcount` during static and live VFS scans (with graceful fallback on older `vn-wordcount` builds), enabling offline verified multi-language counts from `known_wordcounts.json` for encrypted or unsupported titles.
- Displays a subtle **Known DB** (`參考資料庫` / `参考数据库`) badge with tooltip in Game Details whenever a count comes from the reference database, while preserving the multi-language dropdown selector and **Rescan** action.
- Updated the on-demand `vn-wordcount` installer to extract and publish optional `known_wordcounts.json` alongside `vn-wordcount.exe` and the VFS probe DLLs.

## Windows x64

Download and run the standalone `HyggerPresence.exe`.

## SHA-256

```text
DCC2F8011410531ED683B905EC55E5557DF2ADD71988C8F2514FE975D6F6B914  HyggerPresence.exe
```
