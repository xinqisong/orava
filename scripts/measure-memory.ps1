<#
.SYNOPSIS
    只读采集 Orava 主进程及进程树内全部子进程的内存占用（Working Set / Private Bytes）。

.DESCRIPTION
    通过 CIM Win32_Process 的 ParentProcessId 递归识别属于 Orava 主进程树的进程，
    输出明细表与汇总统计。本脚本严格只读，不修改任何系统状态或应用数据。

.PARAMETER ProcessName
    主进程名称（不含 .exe），默认 "Orava"（不区分大小写，兼容正式版与开发构建）。

.PARAMETER ProcessId
    可选：显式指定某个 Orava 主进程 PID。

.PARAMETER Json
    可选：以 JSON 格式输出结构化结果，便于自动化对比。
#>
[CmdletBinding()]
param(
    [string]$ProcessName = 'Orava',
    [int]$ProcessId = 0,
    [switch]$Json
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$allCim = @(Get-CimInstance -ClassName Win32_Process | Select-Object ProcessId, ParentProcessId, Name, CommandLine, WorkingSetSize, PrivatePageCount)

if ($ProcessId -gt 0) {
    $roots = @($allCim | Where-Object { $_.ProcessId -eq $ProcessId })
} else {
    $targetExe = "$ProcessName.exe"
    $roots = @($allCim | Where-Object { $_.Name -ieq $targetExe -or $_.Name -ieq $ProcessName })
}

if ($roots.Count -eq 0) {
    $msg = if ($ProcessId -gt 0) {
        "No running Orava process found with PID $ProcessId."
    } else {
        "No running Orava process found matching '$ProcessName' (or '$ProcessName.exe')."
    }
    if ($Json) {
        [PSCustomObject]@{
            timestampUtc      = (Get-Date).ToUniversalTime().ToString('o')
            found             = $false
            message           = $msg
            processCount      = 0
            totalWorkingSetMB = 0.0
            totalPrivateMB    = 0.0
            processes         = @()
        } | ConvertTo-Json -Depth 4
    } else {
        Write-Host $msg
    }
    exit 0
}

$childrenByParent = @{}
foreach ($p in $allCim) {
    $ppid = [int]$p.ParentProcessId
    if (-not $childrenByParent.ContainsKey($ppid)) {
        $childrenByParent[$ppid] = New-Object System.Collections.Generic.List[object]
    }
    $childrenByParent[$ppid].Add($p)
}

$visited = New-Object 'System.Collections.Generic.HashSet[int]'
$queue = New-Object 'System.Collections.Generic.Queue[object]'
$rootIds = New-Object 'System.Collections.Generic.HashSet[int]'

foreach ($r in $roots) {
    $id = [int]$r.ProcessId
    if ($visited.Add($id)) {
        $null = $rootIds.Add($id)
        $queue.Enqueue($r)
    }
}

$tree = New-Object System.Collections.Generic.List[object]
while ($queue.Count -gt 0) {
    $current = $queue.Dequeue()
    $tree.Add($current)
    $cid = [int]$current.ProcessId
    if ($childrenByParent.ContainsKey($cid)) {
        foreach ($child in $childrenByParent[$cid]) {
            $childId = [int]$child.ProcessId
            if ($visited.Add($childId)) {
                $queue.Enqueue($child)
            }
        }
    }
}

$rows = @(@(foreach ($proc in $tree) {
    $pidInt = [int]$proc.ProcessId
    $wsBytes = [double]$proc.WorkingSetSize
    $privBytes = [double]$proc.PrivatePageCount
    $isRoot = $rootIds.Contains($pidInt)
    [PSCustomObject]@{
        Pid          = $pidInt
        ParentPid    = [int]$proc.ParentProcessId
        Name         = [string]$proc.Name
        Role         = if ($isRoot) { 'main' } else { 'child' }
        WorkingSetMB = [Math]::Round($wsBytes / 1MB, 2)
        PrivateMB    = [Math]::Round($privBytes / 1MB, 2)
    }
}) | Sort-Object -Property @{ Expression = { if ($_.Role -eq 'main') { 0 } else { 1 } } }, @{ Expression = { $_.WorkingSetMB }; Descending = $true })

$totalWs = [Math]::Round((($rows | Measure-Object -Property WorkingSetMB -Sum).Sum), 2)
$totalPriv = [Math]::Round((($rows | Measure-Object -Property PrivateMB -Sum).Sum), 2)

$summary = [PSCustomObject]@{
    timestampUtc      = (Get-Date).ToUniversalTime().ToString('o')
    found             = $true
    processCount      = $rows.Count
    totalWorkingSetMB = $totalWs
    totalPrivateMB    = $totalPriv
    processes         = $rows
}

if ($Json) {
    $summary | ConvertTo-Json -Depth 4
} else {
    Write-Host "Orava Memory Snapshot (UTC: $($summary.timestampUtc))"
    $rows | Format-Table -AutoSize
    Write-Host ("Summary: {0} processes | Total WS={1:N2} MB / Priv={2:N2} MB" -f `
        $summary.processCount, $totalWs, $totalPriv)
}
