# Verify every t!("...") literal in iscrcpy-core source has an entry in i18n_en.rs,
# and every table key appears in code (no typos). Also checks {} placeholder counts.
$ErrorActionPreference = 'Stop'
$src = 'D:\ScrcpyForiOS\crates\iscrcpy-core\src'

function Unescape-Rust([string]$s) {
    $out = ''
    $i = 0
    while ($i -lt $s.Length) {
        $c = $s[$i]
        if ($c -eq '\' -and ($i + 1) -lt $s.Length) {
            $n = $s[$i + 1]
            if ($n -eq 'n') { $out += "`n"; $i += 2; continue }
            if ($n -eq 'r') { $out += "`r"; $i += 2; continue }
            if ($n -eq 't') { $out += "`t"; $i += 2; continue }
            if ($n -eq '\') { $out += '\'; $i += 2; continue }
            if ($n -eq '"') { $out += '"'; $i += 2; continue }
        }
        $out += $c
        $i += 1
    }
    return $out
}

function Count-Placeholders([string]$s) {
    return ([regex]::Matches($s, [regex]::Escape('{}'))).Count
}

# --- Collect table keys (raw -> unescaped) ---
$tableFile = Join-Path $src 'i18n_en.rs'
$tableText = [IO.File]::ReadAllText($tableFile)
$tableKeys = @{}
$rxTable = [regex]'\(\s*"((?:[^"\\]|\\.)*)"'
$m = $rxTable.Matches($tableText)
$tableEntries = 0
foreach ($mm in $m) {
    $raw = $mm.Groups[1].Value
    $key = Unescape-Rust $raw
    if (-not $tableKeys.ContainsKey($key)) {
        $tableKeys[$key] = $raw
        $tableEntries++
    }
}
Write-Output ("TABLE_ENTRIES=$tableEntries")

# --- Collect code keys from every .rs except i18n.rs ---
$codeKeys = @{}   # unescaped -> file
$rxCode = [regex]'(?s)(?<![a-zA-Z_0-9])t!\s*\(\s*"((?:[^"\\]|\\.)*)"'
$files = Get-ChildItem -Path $src -Recurse -Filter *.rs
foreach ($f in $files) {
    if ($f.Name -eq 'i18n.rs') { continue }
    $text = [IO.File]::ReadAllText($f.FullName)
    $mm = $rxCode.Matches($text)
    foreach ($x in $mm) {
        $raw = $x.Groups[1].Value
        $key = Unescape-Rust $raw
        if (-not $codeKeys.ContainsKey($key)) {
            $codeKeys[$key] = $f.FullName
        }
    }
}
Write-Output ("CODE_T_KEYS_UNIQUE=$($codeKeys.Count)")

# --- Diff 1: in code but missing from table ---
$missing = @()
foreach ($k in $codeKeys.Keys) {
    if (-not $tableKeys.ContainsKey($k)) {
        $missing += ("MISSING_IN_TABLE: [{0}]  (code at {1})" -f $k, $codeKeys[$k])
    }
}

# --- Diff 2: in table but not in code (typo) ---
$orphan = @()
foreach ($k in $tableKeys.Keys) {
    if (-not $codeKeys.ContainsKey($k)) {
        $orphan += ("ORPHAN_IN_TABLE: [{0}]" -f $k)
    }
}

# --- Placeholder count check ({} count in zh key vs en value) ---
$phMismatch = @()
$rxPair = [regex]'\(\s*"((?:[^"\\]|\\.)*)"\s*,\s*"((?:[^"\\]|\\.)*)"\s*\)'
$mm2 = $rxPair.Matches($tableText)
foreach ($p in $mm2) {
    $k = Unescape-Rust $p.Groups[1].Value
    $v = Unescape-Rust $p.Groups[2].Value
    if ((Count-Placeholders $k) -ne (Count-Placeholders $v)) {
        $phMismatch += ("PLACEHOLDER_MISMATCH: [{0}] -> [{1}]" -f $k, $v)
    }
}

if ($missing.Count -gt 0) { Write-Output '===== MISSING IN TABLE ====='; $missing | ForEach-Object { Write-Output $_ } }
if ($orphan.Count -gt 0) { Write-Output '===== ORPHAN IN TABLE ====='; $orphan | ForEach-Object { Write-Output $_ } }
if ($phMismatch.Count -gt 0) { Write-Output '===== PLACEHOLDER MISMATCH ====='; $phMismatch | ForEach-Object { Write-Output $_ } }
Write-Output ("MISSING_COUNT=$($missing.Count) ORPHAN_COUNT=$($orphan.Count) PH_MISMATCH_COUNT=$($phMismatch.Count)")
