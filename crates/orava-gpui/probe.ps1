# 使用 pwsh x64 单独运行。测试会模拟全局组合键并切换前台，期间请勿操作键盘。
# 仅在本脚本启动的面板已成功注册快捷键时执行。只读两个屏幕标记，不保存截图。
param([switch]$LatencyOnly)
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System;
using System.Diagnostics;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Threading;

public static class PanelProbe {
    // Toolhelp 每次重新枚举全部后代，避免只盯主进程或按名称漏计。
    [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Unicode)]
    struct Entry {
        public uint size, usage;
        public int pid;
        public UIntPtr heap;
        public uint module, threads;
        public int parent, priority;
        public uint flags;
        [MarshalAs(UnmanagedType.ByValTStr,SizeConst=260)] public string exe;
    }
    [DllImport("kernel32.dll")] static extern IntPtr CreateToolhelp32Snapshot(int flags,int pid);
    [DllImport("kernel32.dll")] static extern bool Process32FirstW(IntPtr h, ref Entry e);
    [DllImport("kernel32.dll")] static extern bool Process32NextW(IntPtr h, ref Entry e);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    public static long[] Memory(int root) {
        var snap = CreateToolhelp32Snapshot(2,0);
        if (snap==(IntPtr)(-1)) throw new Exception("Snapshot failed");
        var tree = new Dictionary<int,List<int>>();
        try {
            var entry = new Entry { size=(uint)Marshal.SizeOf(typeof(Entry)) };
            if(!Process32FirstW(snap,ref entry)) throw new Exception("Empty snapshot");
            do {
                if(!tree.ContainsKey(entry.parent)) tree[entry.parent]=new List<int>();
                tree[entry.parent].Add(entry.pid);
            } while(Process32NextW(snap,ref entry));
        } finally { CloseHandle(snap); }
        var ids = new List<int>{root};
        long priv=0,ws=0;
        for(int i=0; i<ids.Count; i++) {
            int pid=ids[i];
            if(tree.ContainsKey(pid)) ids.AddRange(tree[pid]);
            using(var p=Process.GetProcessById(pid)) {
                priv+=p.PrivateMemorySize64;
                ws+=p.WorkingSet64;
            }
        }
        return new long[]{ids.Count,priv,ws};
    }
    const string User = "user32.dll";
    [DllImport(User)] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport(User)] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out int id);
    [DllImport(User, CharSet=CharSet.Unicode)] static extern IntPtr FindWindow(string cls, string name);
    [DllImport(User)] static extern bool GetWindowRect(IntPtr hwnd, out Rect rect);
    [DllImport(User)] public static extern int GetWindowLong(IntPtr hwnd, int index);
    [DllImport(User)] public static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport(User)] public static extern IntPtr GetForegroundWindow();
    [DllImport(User)] public static extern int GetDpiForWindow(IntPtr hwnd);
    [DllImport(User)] static extern short GetAsyncKeyState(int key);
    [StructLayout(LayoutKind.Explicit, Size=40)]
    struct Key {
        [FieldOffset(0)] public uint type;
        [FieldOffset(8)] public ushort vk;
        [FieldOffset(12)] public uint flags;
    }
    [DllImport(User)] static extern uint SendInput(uint count, Key[] keys, int size);
    [DllImport(User,CharSet=CharSet.Unicode)] public static extern bool PostMessage(IntPtr hwnd, int msg, int wp, int lp);
    [DllImport(User)] static extern IntPtr GetDC(IntPtr hwnd);
    [DllImport(User)] static extern int ReleaseDC(IntPtr hwnd, IntPtr dc);
    [DllImport("gdi32.dll")] static extern int GetPixel(IntPtr dc, int x, int y);

    public struct Rect { public int left, top, right, bottom; }
    public static IntPtr Window;
    public static Rect Bounds;
    public static double Scale;
    static int ownerId;
    public static void Attach(int pid) {
        SetThreadDpiAwarenessContext((IntPtr)(-4));
        for (int i=0; i<200; i++) {
            Window = FindWindow(null,"Orava GPUI");
            int owner;
            GetWindowThreadProcessId(Window,out owner);
            if (owner==pid && GetWindowRect(Window,out Bounds)) {
                ownerId=pid;
                Scale = GetDpiForWindow(Window)/96.0;
                return;
            }
            Thread.Sleep(50);
        }
        throw new Exception("GPUI window not found or multiple instances");
    }

    static int Physical(int n) { return (int)Math.Round(n*Scale); }
    public static void Mouse(int msg, int wp, int x, int y) {
        PostMessage(Window,msg,wp,Physical(x) | (Physical(y)<<16));
    }
    public static void Click(int x, int y) {
        Mouse(0x200,0,x,y);
        Mouse(0x201,1,x,y);
        Mouse(0x202,0,x,y);
    }
    public static void Escape() {
        PostMessage(Window,0x100,27,0x10001);
        PostMessage(Window,0x101,27,unchecked((int)0xc0010001));
        for(int i=0; i<100; i++) {
            Thread.Sleep(10);
            if(!IsWindowVisible(Window)) return;
        }
        throw new Exception("Esc failed or hotkey unavailable");
    }
    public static int Pixel(int x, int y) {
        var dc=GetDC(IntPtr.Zero);
        try { return GetPixel(dc, Bounds.left+Physical(x), Bounds.top+Physical(y)); }
        finally { ReleaseDC(IntPtr.Zero,dc); }
    }

    // 必须先隐藏且屏幕标记消失，避免上一帧残留造成虚假低延迟。
    static bool Painted() {
        return Pixel(24,83)==0x28308b && Pixel(80,63)==0xf2f4f5;
    }
    public static double Recall() {
        int owner;
        GetWindowThreadProcessId(Window, out owner);
        if (owner!=ownerId) throw new Exception("Window gone");
        if (IsWindowVisible(Window) || Painted()) throw new Exception("Still visible");
        // 只在热键注册成功（Esc 能隐藏）且没有按住修饰键时模拟完整组合键。
        foreach(int k in new int[]{16,17,18,86,91,92})
            if(GetAsyncKeyState(k)<0) throw new Exception("Keyboard busy");
        var keys=new Key[8];
        ushort[] chord={17,18,16,86};
        for(int i=0;i<4;i++) {
            keys[i]=new Key{type=1,vk=chord[i]};
            keys[7-i]=new Key{type=1,vk=chord[i],flags=2};
        }
        var timer = Stopwatch.StartNew();
        if(IntPtr.Size!=8 || SendInput(8,keys,40)!=8) throw new Exception("SendInput failed");
        while(timer.ElapsedMilliseconds<2000) {
            if(IsWindowVisible(Window) && GetForegroundWindow()==Window && Painted()) return timer.Elapsed.TotalMilliseconds;
            Thread.Sleep(1);
        }
        throw new Exception("No matching pixels after WM_HOTKEY");
    }
}
'@

if ($MyInvocation.InvocationName -eq '.') { return }
if (Get-Process -Name orava-gpui -ErrorAction SilentlyContinue) {
    throw '请先用退出按钮关闭已有 GPUI 实验窗口'
}

$samples = [Collections.Generic.List[object]]::new()
function Add-MemorySample([string]$stage) {
    $m = [PanelProbe]::Memory($panel.Id)
    $samples.Add([pscustomobject]@{
        stage=$stage
        elapsedMs=$clock.ElapsedMilliseconds
        processes=$m[0]
        privateBytes=$m[1]
        workingSet=$m[2]
    })
}

function Wait-WithSampling {
    $until = $clock.ElapsedMilliseconds + 180
    do {
        Add-MemorySample 'active'
        Start-Sleep -Milliseconds 25
    } while ($clock.ElapsedMilliseconds -lt $until)
}

function Select-Category([int]$x) {
    [PanelProbe]::Click($x,83)
    Wait-WithSampling
    if ([PanelProbe]::Pixel(($x-15),83) -ne 0x28308b) {
        throw "分类切换未呈现，位置 $x"
    }
}

$exe = Resolve-Path "$PSScriptRoot/../../target/release/orava-gpui.exe"
$hwnd = $null
$panel = Start-Process -FilePath $exe.Path -PassThru
try {
    [PanelProbe]::Attach($panel.Id)
    $hwnd = [PanelProbe]::Window
    Start-Sleep -Seconds 2
    if ([PanelProbe]::Pixel(24,83) -ne 0x28308b) { throw '请保持窗口可见，使用默认浅色主题' }
    if (!$LatencyOnly) {
        [PanelProbe]::Escape()
        $clock = [Diagnostics.Stopwatch]::StartNew()
        Start-Sleep -Seconds 15
        Add-MemorySample 'hidden'
        Add-MemorySample 'active'
        "First recall (ms) $([PanelProbe]::Recall())"
        Wait-WithSampling
        for ($round=1; $round -le 20; $round++) {
            Select-Category 150
            [PanelProbe]::Mouse(0x201,1,720,200)
            foreach ($x in 620,520,420,320,220) {
                [PanelProbe]::Mouse(0x200,1,$x,200)
                Add-MemorySample 'active'
                Start-Sleep -Milliseconds 20
            }
            [PanelProbe]::Mouse(0x202,0,220,200)
            Wait-WithSampling
            Select-Category 100
            [void][PanelProbe]::PostMessage($hwnd,0x102,0x677e,1) # 已提交的“松”
            Wait-WithSampling
            if ([PanelProbe]::Pixel(310,180) -ne 0xf2f4f5) { throw '筛选未收窄' }
            [void][PanelProbe]::PostMessage($hwnd,0x100,8,0xe0001)
            [void][PanelProbe]::PostMessage($hwnd,0x101,8,0xe0001)
            Wait-WithSampling
            if ([PanelProbe]::Pixel(310,180) -eq 0xf2f4f5) { throw '退格未恢复列表' }
            Select-Category 40
        }
        [PanelProbe]::Escape()
        Start-Sleep -Seconds 20
        Add-MemorySample 'recovered'
        $samples | Export-Csv "$PSScriptRoot/../../target/gpui-memory.csv"
        $samples | Group-Object stage | ForEach-Object {
            [pscustomobject]@{
                stage=$_.Name
                samples=$_.Count
                processes=($_.Group.processes | Sort-Object -Unique) -join ','
                privateMiB=[Math]::Round(($_.Group.privateBytes | Measure-Object -Maximum).Maximum / 1MB,2)
                wsMiB=[Math]::Round(($_.Group.workingSet | Measure-Object -Maximum).Maximum / 1MB,2)
            }
        } | Format-Table
        "After recovery (ms) $([PanelProbe]::Recall())"
        Start-Sleep -Milliseconds 500
    }
    $times = foreach ($i in 1..10) {
        [PanelProbe]::Escape()
        Start-Sleep -Milliseconds 500
        [PanelProbe]::Recall()
        Start-Sleep -Milliseconds 500
    }
    $rank = $times | Sort-Object
    "Recall (ms) $($times -join ', ')"
    "Nearest rank P50=$($rank[4]) P95=$($rank[9]) Max=$($rank[9])"
} finally {
    if ($hwnd -and !$panel.HasExited) {
        [void][PanelProbe]::PostMessage($hwnd,16,0,0)
        if (!$panel.WaitForExit(3000)) { throw '实验窗口未按时退出' }
    }
}
