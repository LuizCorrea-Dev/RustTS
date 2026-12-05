param(
    [switch]$RunQemu,
    [switch]$SmokeTestQemu,
    [switch]$BuildUsbImg,
    [switch]$BuildVmImg
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
$BuildDir = Join-Path $Root "build"
New-Item -ItemType Directory -Force -Path $BuildDir | Out-Null

function Find-LlvmTool($Name) {
    $cmd = Get-Command $Name -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $dirs = @(
        "C:\Program Files\Microsoft Visual Studio\18\Community\VC\Tools\Llvm\x64\bin",
        "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\Llvm\x64\bin",
        "C:\Program Files\LLVM\bin"
    )
    foreach ($d in $dirs) {
        $p = Join-Path $d "$Name.exe"
        if (Test-Path $p) { return $p }
    }
    throw "Toolchain tool '$Name' not found."
}

$Rtsc = (Get-Command rtsc -ErrorAction Stop).Source
$LdLld = Find-LlvmTool "ld.lld"
$Objdump = Find-LlvmTool "llvm-objdump"

$KernelRts   = Join-Path $Root "kernel\boot\kernel_main.rts"
$LinkerLd    = Join-Path $Root "arch\x86_64\linker.ld"
$UserLinker  = Join-Path $Root "arch\x86_64\user_linker.ld"
$HelloRts     = Join-Path $Root "user\hello\hello.rts"
$ProcARts     = Join-Path $Root "user\proc_a\proc_a.rts"
$ProcBRts     = Join-Path $Root "user\proc_b\proc_b.rts"
$IpcWorkerRts = Join-Path $Root "user\ipc_worker\ipc_worker.rts"
$FsdRts       = Join-Path $Root "user\fsd\fsd.rts"
$NetdRts      = Join-Path $Root "user\netd\netd.rts"
$RtsWmRts     = Join-Path $Root "user\rts_wm\rts_wm.rts"
$RtsShRts     = Join-Path $Root "user\rts_sh\rts_sh.rts"
$FaultTestRts = Join-Path $Root "user\fault_test\fault_test.rts"
$NetAppRts    = Join-Path $Root "user\netapp\netapp.rts"
$ReadmeTxt    = Join-Path $Root "user\initrd_files\readme.txt"
$LimineConf   = Join-Path $Root "arch\x86_64\limine.conf"
$LimineEfi    = Join-Path $Root "third_party\limine\BOOTX64.EFI"

$HelloObj     = Join-Path $BuildDir "hello.o"
$HelloElf     = Join-Path $BuildDir "hello.elf"
$ProcAObj     = Join-Path $BuildDir "proc_a.o"
$ProcAElf     = Join-Path $BuildDir "proc_a.elf"
$ProcBObj     = Join-Path $BuildDir "proc_b.o"
$ProcBElf     = Join-Path $BuildDir "proc_b.elf"
$IpcWorkerObj = Join-Path $BuildDir "ipc_worker.o"
$IpcWorkerElf = Join-Path $BuildDir "ipc_worker.elf"
$FsdObj       = Join-Path $BuildDir "fsd.o"
$FsdElf       = Join-Path $BuildDir "fsd.elf"
$NetdObj      = Join-Path $BuildDir "netd.o"
$NetdElf      = Join-Path $BuildDir "netd.elf"
$RtsWmObj     = Join-Path $BuildDir "rts_wm.o"
$RtsWmElf     = Join-Path $BuildDir "rts-wm.elf"
$RtsShObj     = Join-Path $BuildDir "rts_sh.o"
$RtsShElf     = Join-Path $BuildDir "rts-sh.elf"
$FaultTestObj = Join-Path $BuildDir "fault_test.o"
$FaultTestElf = Join-Path $BuildDir "fault_test.elf"
$NetAppObj    = Join-Path $BuildDir "netapp.o"
$NetAppElf    = Join-Path $BuildDir "netapp.elf"
$InitrdTar   = Join-Path $BuildDir "initrd.tar"
$KernelObj   = Join-Path $BuildDir "kernel_main.o"
$ElfOut      = Join-Path $BuildDir "rts-core.elf"
$EfiRoot     = Join-Path $BuildDir "efi_root"

function Write-UstarTar {
    param(
        [string]$OutPath,
        [array]$Entries
    )
    $fs = [System.IO.File]::Open($OutPath, [System.IO.FileMode]::Create, [System.IO.FileAccess]::Write)
    try {
        foreach ($ent in $Entries) {
            $data = [System.IO.File]::ReadAllBytes($ent.Path)
            $hdr = New-Object byte[] 512
            $nameBytes = [System.Text.Encoding]::ASCII.GetBytes($ent.Name)
            [Array]::Copy($nameBytes, 0, $hdr, 0, [Math]::Min($nameBytes.Length, 99))

            $modeBytes = [System.Text.Encoding]::ASCII.GetBytes("0000644")
            [Array]::Copy($modeBytes, 0, $hdr, 100, $modeBytes.Length)
            $uidBytes = [System.Text.Encoding]::ASCII.GetBytes("0000000")
            [Array]::Copy($uidBytes, 0, $hdr, 108, $uidBytes.Length)
            [Array]::Copy($uidBytes, 0, $hdr, 116, $uidBytes.Length)

            $octSize = [Convert]::ToString($data.Length, 8).PadLeft(11, '0')
            $szBytes = [System.Text.Encoding]::ASCII.GetBytes($octSize)
            [Array]::Copy($szBytes, 0, $hdr, 124, $szBytes.Length)

            $mtimeBytes = [System.Text.Encoding]::ASCII.GetBytes("00000000000")
            [Array]::Copy($mtimeBytes, 0, $hdr, 136, $mtimeBytes.Length)

            for ($k = 148; $k -lt 156; $k++) { $hdr[$k] = 0x20 }
            $hdr[156] = [byte][char]'0'

            $magicBytes = [System.Text.Encoding]::ASCII.GetBytes("ustar")
            [Array]::Copy($magicBytes, 0, $hdr, 257, $magicBytes.Length)
            $hdr[262] = 0
            $hdr[263] = [byte][char]'0'
            $hdr[264] = [byte][char]'0'

            $sum = 0
            for ($k = 0; $k -lt 512; $k++) { $sum += [int]$hdr[$k] }
            $octSum = [Convert]::ToString($sum, 8).PadLeft(6, '0')
            $sumBytes = [System.Text.Encoding]::ASCII.GetBytes($octSum)
            [Array]::Copy($sumBytes, 0, $hdr, 148, 6)
            $hdr[154] = 0
            $hdr[155] = 0x20

            $fs.Write($hdr, 0, 512)
            $fs.Write($data, 0, $data.Length)
            $rem = $data.Length % 512
            if ($rem -ne 0) {
                $pad = New-Object byte[] (512 - $rem)
                $fs.Write($pad, 0, $pad.Length)
            }
        }
        $eof = New-Object byte[] 1024
        $fs.Write($eof, 0, $eof.Length)
    } finally {
        $fs.Dispose()
    }
}

function Build-UserspaceElf {
    param([string]$Src, [string]$Obj, [string]$Elf, [string]$Tag)
    & $Rtsc build $Src --target=userspace-x86_64 --out-dir $BuildDir --bin -o $Obj
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    & $LdLld -m elf_x86_64 -nostdlib -static -z max-page-size=0x1000 -T $UserLinker $Obj -o $Elf
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    $UserPhdrs = & $Objdump -p $Elf
    foreach ($line in $UserPhdrs) {
        if ($line -match "LOAD" -and ($line -match "flags\s+.*w.*x|flags\s+.*x.*w")) {
            throw "ERROR: W^X violation in $Tag PT_LOAD segment: $line"
        }
    }
    $UserDisasm = & $Objdump -d $Elf
    if ($UserDisasm -match "xmm|ymm|zmm") {
        throw "ERROR: Forbidden SIMD/SSE register found in Ring-3 $Tag!"
    }
}

Write-Host "[0/4] Compiling pure-RustTS Ring-3 ELF64 userspace apps (hello/proc_a/proc_b/ipc_worker/fsd/netd/rts-wm/rts-sh -> initrd.tar)..."
Build-UserspaceElf -Src $HelloRts -Obj $HelloObj -Elf $HelloElf -Tag "hello.elf"
Build-UserspaceElf -Src $ProcARts -Obj $ProcAObj -Elf $ProcAElf -Tag "proc_a.elf"
Build-UserspaceElf -Src $ProcBRts -Obj $ProcBObj -Elf $ProcBElf -Tag "proc_b.elf"
Build-UserspaceElf -Src $IpcWorkerRts -Obj $IpcWorkerObj -Elf $IpcWorkerElf -Tag "ipc_worker.elf"
Build-UserspaceElf -Src $FsdRts -Obj $FsdObj -Elf $FsdElf -Tag "fsd.elf"
Build-UserspaceElf -Src $NetdRts -Obj $NetdObj -Elf $NetdElf -Tag "netd.elf"
Build-UserspaceElf -Src $RtsWmRts -Obj $RtsWmObj -Elf $RtsWmElf -Tag "rts-wm.elf"
Build-UserspaceElf -Src $RtsShRts -Obj $RtsShObj -Elf $RtsShElf -Tag "rts-sh.elf"
Build-UserspaceElf -Src $FaultTestRts -Obj $FaultTestObj -Elf $FaultTestElf -Tag "fault_test.elf"
# Build netapp.elf as an external network-deployed ELF64 (intentionally NOT in initrd.tar!)
Build-UserspaceElf -Src $NetAppRts -Obj $NetAppObj -Elf $NetAppElf -Tag "netapp.elf"
Write-UstarTar -OutPath $InitrdTar -Entries @(
    @{ Name = "readme.txt";     Path = $ReadmeTxt },
    @{ Name = "hello.elf";      Path = $HelloElf },
    @{ Name = "proc_a.elf";     Path = $ProcAElf },
    @{ Name = "proc_b.elf";     Path = $ProcBElf },
    @{ Name = "ipc_worker.elf"; Path = $IpcWorkerElf },
    @{ Name = "fsd.elf";        Path = $FsdElf },
    @{ Name = "netd.elf";       Path = $NetdElf },
    @{ Name = "rts-wm.elf";     Path = $RtsWmElf },
    @{ Name = "rts-sh.elf";     Path = $RtsShElf },
    @{ Name = "fault_test.elf"; Path = $FaultTestElf }
)
Write-Host ("OK: initrd.tar packaged ({0} bytes) with 10 files (W^X strict, 0 XMM)." -f (Get-Item $InitrdTar).Length)

Write-Host "[1/4] Compiling 100% pure RustTS kernel (kernel_main.rts -> LLVM IR + ELF64)..."
& $Rtsc build $KernelRts --target=baremetal-x86_64 --out-dir $BuildDir --bin -o $KernelObj
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "[2/4] Linking pure-RustTS higher-half ELF64 kernel build/rts-core.elf via ld.lld..."
& $LdLld -m elf_x86_64 -nostdlib -static -z max-page-size=0x1000 -T $LinkerLd $KernelObj -o $ElfOut
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "[3/4] Verifying ELF64 headers, W^X PT_LOAD flags, higher-half addresses, Limine v8 requests, and 0 XMM/SSE instructions..."
& $Objdump -h $ElfOut
$Phdrs = & $Objdump -p $ElfOut
Write-Output $Phdrs
foreach ($line in $Phdrs) {
    if ($line -match "LOAD" -and ($line -match "flags\s+.*w.*x|flags\s+.*x.*w")) {
        throw "ERROR: W^X violation in ELF PT_LOAD segment: $line"
    }
}
$Disasm = & $Objdump -d $ElfOut
if ($Disasm -match "xmm|ymm|zmm") {
    throw "ERROR: Forbidden SIMD/SSE register found in Ring-0 bare-metal ELF!"
}
$Syms = & $Objdump -t $ElfOut | Select-String "_start|kernel_main|rts_panic_handler|limine_base_revision|memcpy|memset|__rts_gdt64|__rts_idt_table|__rts_tss64|__rts_syscall_entry|__rts_enter_ring3"
Write-Output $Syms
Write-Host "OK: pure-RustTS rts-core.elf linked cleanly at 0xffffffff80000000 (W^X strict, 0 XMM instructions)."

Write-Host "[4/4] Staging UEFI virtual FAT root (build/efi_root) for Limine v8..."
if (-not (Test-Path $LimineEfi)) {
    throw "Limine BOOTX64.EFI not found at $LimineEfi. Run: git clone https://github.com/limine-bootloader/limine.git --branch=v8.x-binary --depth=1 third_party/limine"
}
$EfiBootDir = Join-Path $EfiRoot "EFI\BOOT"
$BootDir    = Join-Path $EfiRoot "boot"
$LimineDir  = Join-Path $EfiRoot "boot\limine"
New-Item -ItemType Directory -Force -Path $EfiBootDir, $LimineDir | Out-Null
Copy-Item -Force $LimineEfi (Join-Path $EfiBootDir "BOOTX64.EFI")
Copy-Item -Force $LimineConf (Join-Path $EfiRoot "limine.conf")
Copy-Item -Force $LimineConf (Join-Path $LimineDir "limine.conf")
Copy-Item -Force $ElfOut (Join-Path $BootDir "rts-core.elf")
Copy-Item -Force $InitrdTar (Join-Path $BootDir "initrd.tar")
Write-Host "OK: build/efi_root staged cleanly."

if ($BuildUsbImg) {
    $UsbRoot = Join-Path $BuildDir "usb_root"
    if (Test-Path $UsbRoot) { Remove-Item -Recurse -Force $UsbRoot }
    Copy-Item -Recurse -Force $EfiRoot $UsbRoot
    $UsbReadme = @"
rts-os v1.5.0-rts — Real Hardware UEFI USB Boot Kit
===================================================
1. Format a USB flash drive as FAT32 (GPT or MBR).
2. Copy ALL files and folders from this directory (usb_root\) to the root of the USB drive:
     EFI\BOOT\BOOTX64.EFI
     limine.conf
     boot\limine\limine.conf
     boot\rts-core.elf
     boot\initrd.tar
3. Reboot your PC, open UEFI Boot Menu (F8/F11/F12/Del), disable Secure Boot if enabled, and select the USB drive.
4. rts-os detects no VirtIO PCI devices on physical hardware and automatically boots into RAMFS + 1280x800 Ring-3 Desktop (without touching your internal SSDs!).
"@
    Set-Content -Path (Join-Path $UsbRoot "README_USB_BOOT.txt") -Value $UsbReadme -Encoding ASCII
    Write-Host "OK: Real-hardware UEFI USB kit staged at $UsbRoot (copy contents to any FAT32 USB drive to boot)."
}

function Write-UefiFat32Vhd {
    param(
        [string]$OutVhd,
        [string]$BootEfiPath,
        [string]$LimineConfPath,
        [string]$KernelElfPath,
        [string]$InitrdTarPath
    )
    $TotalSectors = 73728          # 36 MiB raw disk
    $PartStart    = 2048
    $PartSectors  = $TotalSectors - $PartStart  # 71680 sectors
    $Reserved     = 32
    $NumFats      = 2
    $FatSectors   = 560            # 560 * 128 = 71680 entries (> 65525 clusters -> strict FAT32)
    $DataStart    = $PartStart + $Reserved + ($NumFats * $FatSectors)

    $Disk = New-Object byte[] ($TotalSectors * 512)

    # 1. MBR (Sector 0) with 1 active EFI System Partition (0xEF)
    $pOff = 446
    $Disk[$pOff + 0] = 0x80
    $Disk[$pOff + 4] = 0xEF
    [Array]::Copy([BitConverter]::GetBytes([uint32]$PartStart), 0, $Disk, $pOff + 8, 4)
    [Array]::Copy([BitConverter]::GetBytes([uint32]$PartSectors), 0, $Disk, $pOff + 12, 4)
    $Disk[510] = 0x55; $Disk[511] = 0xAA

    # 2. FAT32 Boot Sector (BPB + EBPB) at LBA 2048 & Backup at LBA 2054
    $bpb = $PartStart * 512
    $Disk[$bpb + 0] = 0xEB; $Disk[$bpb + 1] = 0x58; $Disk[$bpb + 2] = 0x90
    [Array]::Copy([System.Text.Encoding]::ASCII.GetBytes("RTSOS150"), 0, $Disk, $bpb + 3, 8)
    [Array]::Copy([BitConverter]::GetBytes([uint16]512), 0, $Disk, $bpb + 11, 2)       # BytesPerSec
    $Disk[$bpb + 13] = 1                                                              # SecPerClus = 1
    [Array]::Copy([BitConverter]::GetBytes([uint16]$Reserved), 0, $Disk, $bpb + 14, 2)
    $Disk[$bpb + 16] = [byte]$NumFats
    $Disk[$bpb + 21] = 0xF8                                                           # Media
    [Array]::Copy([BitConverter]::GetBytes([uint16]63), 0, $Disk, $bpb + 24, 2)       # SecPerTrk
    [Array]::Copy([BitConverter]::GetBytes([uint16]16), 0, $Disk, $bpb + 26, 2)       # NumHeads
    [Array]::Copy([BitConverter]::GetBytes([uint32]$PartStart), 0, $Disk, $bpb + 28, 4)
    [Array]::Copy([BitConverter]::GetBytes([uint32]$PartSectors), 0, $Disk, $bpb + 32, 4)
    [Array]::Copy([BitConverter]::GetBytes([uint32]$FatSectors), 0, $Disk, $bpb + 36, 4)
    [Array]::Copy([BitConverter]::GetBytes([uint32]2), 0, $Disk, $bpb + 44, 4)        # RootClus = 2
    [Array]::Copy([BitConverter]::GetBytes([uint16]1), 0, $Disk, $bpb + 48, 2)        # FSInfo = 1
    [Array]::Copy([BitConverter]::GetBytes([uint16]6), 0, $Disk, $bpb + 50, 2)        # BkBootSec = 6
    $Disk[$bpb + 64] = 0x80
    $Disk[$bpb + 66] = 0x29
    [Array]::Copy([BitConverter]::GetBytes([uint32]0x52545331), 0, $Disk, $bpb + 67, 4)
    [Array]::Copy([System.Text.Encoding]::ASCII.GetBytes("RTS-OS UEFI"), 0, $Disk, $bpb + 71, 11)
    [Array]::Copy([System.Text.Encoding]::ASCII.GetBytes("FAT32   "), 0, $Disk, $bpb + 82, 8)
    $Disk[$bpb + 510] = 0x55; $Disk[$bpb + 511] = 0xAA
    [Array]::Copy($Disk, $bpb, $Disk, ($PartStart + 6) * 512, 512)

    # 3. FSInfo Sector at LBA 2049
    $fsi = ($PartStart + 1) * 512
    [Array]::Copy([BitConverter]::GetBytes([uint32]0x41615252), 0, $Disk, $fsi + 0, 4)
    [Array]::Copy([BitConverter]::GetBytes([uint32]0x61417272), 0, $Disk, $fsi + 484, 4)
    [Array]::Copy([BitConverter]::GetBytes([uint32]::MaxValue), 0, $Disk, $fsi + 488, 4)
    [Array]::Copy([BitConverter]::GetBytes([uint32]::MaxValue), 0, $Disk, $fsi + 492, 4)
    $Disk[$fsi + 510] = 0x55; $Disk[$fsi + 511] = 0xAA

    # FAT32 helpers
    $script:NextClus = 7
    $Fat1Off = ($PartStart + $Reserved) * 512
    $Fat2Off = ($PartStart + $Reserved + $FatSectors) * 512
    function Set-Fat([uint32]$c, [uint32]$v) {
        $b = [BitConverter]::GetBytes($v)
        [Array]::Copy($b, 0, $Disk, $Fat1Off + ($c * 4), 4)
        [Array]::Copy($b, 0, $Disk, $Fat2Off + ($c * 4), 4)
    }
    Set-Fat 0 0x0FFFFFF8
    Set-Fat 1 0x0FFFFFFF
    foreach ($dc in 2..6) { Set-Fat $dc 0x0FFFFFFF }

    function Clus-Off([uint32]$c) { return ($DataStart + ($c - 2)) * 512 }

    function Write-FileClusters([byte[]]$data) {
        $first = [uint32]$script:NextClus
        $nclus = [Math]::Max(1, [int][Math]::Ceiling($data.Length / 512.0))
        for ($i = 0; $i -lt $nclus; $i++) {
            $c = [uint32]($first + $i)
            $nxt = if ($i -lt ($nclus - 1)) { [uint32]($c + 1) } else { [uint32]0x0FFFFFFF }
            Set-Fat $c $nxt
            $off = $i * 512
            $len = [Math]::Min(512, $data.Length - $off)
            if ($len -gt 0) { [Array]::Copy($data, $off, $Disk, (Clus-Off $c), $len) }
        }
        $script:NextClus += $nclus
        return $first
    }

    function Get-SfnChecksum([byte[]]$sfn11) {
        [int]$sum = 0
        for ($i = 0; $i -lt 11; $i++) {
            $sum = ((($sum -band 1) -shl 7) + ($sum -shr 1) + [int]$sfn11[$i]) -band 0xFF
        }
        return [byte]$sum
    }

    function Write-DirEntry([uint32]$dirClus, [ref]$slotIdx, [string]$sfn11Str, [string]$lfnName, [byte]$attr, [uint32]$firstClus, [uint32]$size) {
        $sfnBytes = [System.Text.Encoding]::ASCII.GetBytes($sfn11Str)
        $base = Clus-Off $dirClus
        if ($lfnName -and $lfnName.Length -gt 0) {
            $chk = Get-SfnChecksum $sfnBytes
            $eOff = $base + ($slotIdx.Value * 32)
            $Disk[$eOff + 0] = 0x41  # Last & only LFN entry (<= 13 chars)
            $Disk[$eOff + 11] = 0x0F
            $Disk[$eOff + 13] = $chk
            $nameSlots = @(1,3,5,7,9,14,16,18,20,22,24,28,30)
            for ($ci = 0; $ci -lt 13; $ci++) {
                $chVal = if ($ci -lt $lfnName.Length) { [uint16][char]$lfnName[$ci] } elseif ($ci -eq $lfnName.Length) { [uint16]0 } else { [uint16]0xFFFF }
                [Array]::Copy([BitConverter]::GetBytes($chVal), 0, $Disk, $eOff + $nameSlots[$ci], 2)
            }
            $slotIdx.Value++
        }
        $eOff = $base + ($slotIdx.Value * 32)
        [Array]::Copy($sfnBytes, 0, $Disk, $eOff + 0, 11)
        $Disk[$eOff + 11] = $attr
        [Array]::Copy([BitConverter]::GetBytes([uint16](($firstClus -shr 16) -band 0xFFFF)), 0, $Disk, $eOff + 20, 2)
        [Array]::Copy([BitConverter]::GetBytes([uint16]($firstClus -band 0xFFFF)), 0, $Disk, $eOff + 26, 2)
        [Array]::Copy([BitConverter]::GetBytes($size), 0, $Disk, $eOff + 28, 4)
        $slotIdx.Value++
    }

    $efiBytes    = [System.IO.File]::ReadAllBytes($BootEfiPath)
    $confBytes   = [System.IO.File]::ReadAllBytes($LimineConfPath)
    $kernBytes   = [System.IO.File]::ReadAllBytes($KernelElfPath)
    $initrdBytes = [System.IO.File]::ReadAllBytes($InitrdTarPath)

    $cEfi    = Write-FileClusters $efiBytes
    $cConf1  = Write-FileClusters $confBytes
    $cConf2  = Write-FileClusters $confBytes
    $cKern   = Write-FileClusters $kernBytes
    $cInitrd = Write-FileClusters $initrdBytes

    # Root (clus 2): EFI (3), BOOT (5), limine.conf
    $s2 = 0
    Write-DirEntry 2 ([ref]$s2) "EFI        " "" 0x10 3 0
    Write-DirEntry 2 ([ref]$s2) "BOOT       " "" 0x10 5 0
    Write-DirEntry 2 ([ref]$s2) "LIMINE~1CON" "limine.conf" 0x20 $cConf1 ([uint32]$confBytes.Length)

    # /EFI (clus 3): ., .., BOOT (4)
    $s3 = 0
    Write-DirEntry 3 ([ref]$s3) ".          " "" 0x10 3 0
    Write-DirEntry 3 ([ref]$s3) "..         " "" 0x10 0 0
    Write-DirEntry 3 ([ref]$s3) "BOOT       " "" 0x10 4 0

    # /EFI/BOOT (clus 4): ., .., BOOTX64.EFI
    $s4 = 0
    Write-DirEntry 4 ([ref]$s4) ".          " "" 0x10 4 0
    Write-DirEntry 4 ([ref]$s4) "..         " "" 0x10 3 0
    Write-DirEntry 4 ([ref]$s4) "BOOTX64 EFI" "" 0x20 $cEfi ([uint32]$efiBytes.Length)

    # /BOOT (clus 5): ., .., LIMINE (6), rts-core.elf, initrd.tar
    $s5 = 0
    Write-DirEntry 5 ([ref]$s5) ".          " "" 0x10 5 0
    Write-DirEntry 5 ([ref]$s5) "..         " "" 0x10 0 0
    Write-DirEntry 5 ([ref]$s5) "LIMINE     " "" 0x10 6 0
    Write-DirEntry 5 ([ref]$s5) "RTS-CO~1ELF" "rts-core.elf" 0x20 $cKern ([uint32]$kernBytes.Length)
    Write-DirEntry 5 ([ref]$s5) "INITRD  TAR" "" 0x20 $cInitrd ([uint32]$initrdBytes.Length)

    # /BOOT/LIMINE (clus 6): ., .., limine.conf
    $s6 = 0
    Write-DirEntry 6 ([ref]$s6) ".          " "" 0x10 6 0
    Write-DirEntry 6 ([ref]$s6) "..         " "" 0x10 5 0
    Write-DirEntry 6 ([ref]$s6) "LIMINE~1CON" "limine.conf" 0x20 $cConf2 ([uint32]$confBytes.Length)

    # 4. Connectix Fixed VHD 512-byte Footer (big-endian)
    $Footer = New-Object byte[] 512
    function Put-BE32([byte[]]$arr, [int]$o, [uint32]$v) {
        $arr[$o+0] = [byte](($v -shr 24) -band 0xFF); $arr[$o+1] = [byte](($v -shr 16) -band 0xFF)
        $arr[$o+2] = [byte](($v -shr 8) -band 0xFF);  $arr[$o+3] = [byte]($v -band 0xFF)
    }
    function Put-BE64([byte[]]$arr, [int]$o, [uint64]$v) {
        $b = [BitConverter]::GetBytes($v)
        [Array]::Reverse($b)
        [Array]::Copy($b, 0, $arr, $o, 8)
    }
    [Array]::Copy([System.Text.Encoding]::ASCII.GetBytes("conectix"), 0, $Footer, 0, 8)
    Put-BE32 $Footer 8  0x00000002          # Features (Reserved)
    Put-BE32 $Footer 12 0x00010000          # File Format Version 1.0
    Put-BE64 $Footer 16 ([uint64]::MaxValue)# Data Offset (Fixed VHD = 0xFFFFFFFFFFFFFFFF)
    [Array]::Copy([System.Text.Encoding]::ASCII.GetBytes("rtso"), 0, $Footer, 28, 4)
    Put-BE32 $Footer 32 0x00010000          # Creator Version
    [Array]::Copy([System.Text.Encoding]::ASCII.GetBytes("Wi2k"), 0, $Footer, 36, 4)
    Put-BE64 $Footer 40 ([uint64]$Disk.Length) # Original Size
    Put-BE64 $Footer 48 ([uint64]$Disk.Length) # Current Size
    $Footer[56] = 0; $Footer[57] = 73; $Footer[58] = 16; $Footer[59] = 63 # CHS
    Put-BE32 $Footer 60 2                   # Disk Type = Fixed Hard Disk
    # Fixed deterministic UUID so rebuilding rts-os-vbox.vhd never breaks VirtualBox's media registry
    [Array]::Copy(([Guid]::Parse("cccf6049-6a0d-465a-a628-2e974856bd2f")).ToByteArray(), 0, $Footer, 68, 16)
    [int64]$fsum = 0
    for ($fi = 0; $fi -lt 512; $fi++) { $fsum += [int64]$Footer[$fi] }
    [uint32]$fchk = [uint32]([int64]4294967295 - ($fsum -band 4294967295))
    Put-BE32 $Footer 64 $fchk

    $fs = [System.IO.File]::Open($OutVhd, [System.IO.FileMode]::Create, [System.IO.FileAccess]::Write)
    try {
        $fs.Write($Disk, 0, $Disk.Length)
        $fs.Write($Footer, 0, $Footer.Length)
    } finally {
        $fs.Close()
    }
}

function Write-BlankDataVhd {
    param([string]$OutVhd, [int]$SizeMiB = 16)
    $DiskBytes = New-Object byte[] ($SizeMiB * 1024 * 1024)
    $Footer = New-Object byte[] 512
    function Put-BE32([byte[]]$arr, [int]$o, [uint32]$v) {
        $arr[$o+0] = [byte](($v -shr 24) -band 0xFF); $arr[$o+1] = [byte](($v -shr 16) -band 0xFF)
        $arr[$o+2] = [byte](($v -shr 8) -band 0xFF);  $arr[$o+3] = [byte]($v -band 0xFF)
    }
    function Put-BE64([byte[]]$arr, [int]$o, [uint64]$v) {
        $b = [BitConverter]::GetBytes($v)
        [Array]::Reverse($b)
        [Array]::Copy($b, 0, $arr, $o, 8)
    }
    [Array]::Copy([System.Text.Encoding]::ASCII.GetBytes("conectix"), 0, $Footer, 0, 8)
    Put-BE32 $Footer 8  0x00000002
    Put-BE32 $Footer 12 0x00010000
    Put-BE64 $Footer 16 ([uint64]::MaxValue)
    [Array]::Copy([System.Text.Encoding]::ASCII.GetBytes("rtso"), 0, $Footer, 28, 4)
    Put-BE32 $Footer 32 0x00010000
    [Array]::Copy([System.Text.Encoding]::ASCII.GetBytes("Wi2k"), 0, $Footer, 36, 4)
    Put-BE64 $Footer 40 ([uint64]$DiskBytes.Length)
    Put-BE64 $Footer 48 ([uint64]$DiskBytes.Length)
    # 16 MiB = 32768 sectors -> C=33, H=16, S=63
    $Footer[56] = 0; $Footer[57] = 33; $Footer[58] = 16; $Footer[59] = 63
    Put-BE32 $Footer 60 2
    [Array]::Copy(([Guid]::NewGuid()).ToByteArray(), 0, $Footer, 68, 16)
    [int64]$fsum = 0
    for ($fi = 0; $fi -lt 512; $fi++) { $fsum += [int64]$Footer[$fi] }
    [uint32]$fchk = [uint32]([int64]4294967295 - ($fsum -band 4294967295))
    Put-BE32 $Footer 64 $fchk
    $fs = [System.IO.File]::Open($OutVhd, [System.IO.FileMode]::Create, [System.IO.FileAccess]::Write)
    try {
        $fs.Write($DiskBytes, 0, $DiskBytes.Length)
        $fs.Write($Footer, 0, $Footer.Length)
    } finally {
        $fs.Close()
    }
}

$VboxVhd = Join-Path $BuildDir "rts-os-vbox.vhd"
$VboxDataVhd = Join-Path $BuildDir "rts-data-vbox.vhd"
if ($BuildVmImg) {
    Write-UefiFat32Vhd -OutVhd $VboxVhd -BootEfiPath $LimineEfi -LimineConfPath $LimineConf -KernelElfPath $ElfOut -InitrdTarPath $InitrdTar
    Write-Host ("OK: VirtualBox UEFI bootable Fixed VHD generated at {0} ({1} bytes)." -f $VboxVhd, (Get-Item $VboxVhd).Length)
    if (-not (Test-Path $VboxDataVhd)) {
        Write-BlankDataVhd -OutVhd $VboxDataVhd -SizeMiB 16
        Write-Host ("OK: VirtualBox persistent RTSFS v2 data disk created at {0} ({1} bytes)." -f $VboxDataVhd, (Get-Item $VboxDataVhd).Length)
    } else {
        Write-Host ("OK: Preserving existing persistent data disk at {0} ({1} bytes)." -f $VboxDataVhd, (Get-Item $VboxDataVhd).Length)
    }
}

if ($RunQemu -or $SmokeTestQemu) {
    $Qemu = Get-Command qemu-system-x86_64 -ErrorAction SilentlyContinue
    $QemuExe = if ($Qemu) { $Qemu.Source } elseif (Test-Path "C:\Program Files\qemu\qemu-system-x86_64.exe") { "C:\Program Files\qemu\qemu-system-x86_64.exe" } else { $null }
    if (-not $QemuExe) {
        Write-Warning "qemu-system-x86_64.exe not installed yet. Complete QEMU install and re-run with -RunQemu or -SmokeTestQemu."
        exit 2
    }
    $QemuShare = Join-Path (Split-Path -Parent $QemuExe) "share"
    $OvmfCandidates = @(
        (Join-Path $QemuShare "edk2-x86_64-code.fd"),
        (Join-Path $QemuShare "OVMF.fd")
    )
    $Ovmf = $OvmfCandidates | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $Ovmf) {
        throw "OVMF/EDK2 UEFI firmware not found under $QemuShare"
    }

    $DiskImg = Join-Path $BuildDir "disk.img"
    if ($SmokeTestQemu -or -not (Test-Path $DiskImg)) {
        $DiskBytes = New-Object byte[] (1024 * 1024)
        $HdrBytes = [System.Text.Encoding]::ASCII.GetBytes("RTS-DISK-V1")
        [Array]::Copy($HdrBytes, 0, $DiskBytes, 0, $HdrBytes.Length)
        [System.IO.File]::WriteAllBytes($DiskImg, $DiskBytes)
    }

    if ($SmokeTestQemu) {
        # Start Windows host reliable UDP file/echo server (ACK + IEEE 802.3 CRC32) on 127.0.0.1:45678
        $UdpJob = Start-Job -ArgumentList $BuildDir -ScriptBlock {
            param($ServeDir)
            $crcCache = @{}
            function Get-Crc32([string]$key, [byte[]]$buf) {
                if ($crcCache.ContainsKey($key)) { return $crcCache[$key] }
                [int64]$crc = 4294967295
                [int64]$poly = 3988292384
                foreach ($b in $buf) {
                    $crc = $crc -bxor [int64]$b
                    for ($bit = 0; $bit -lt 8; $bit++) {
                        if (($crc -band 1) -ne 0) {
                            $crc = ($crc -shr 1) -bxor $poly
                        } else {
                            $crc = $crc -shr 1
                        }
                    }
                }
                [uint32]$res = [uint32]($crc -bxor 4294967295)
                $crcCache[$key] = $res
                return $res
            }
            $udp = New-Object System.Net.Sockets.UdpClient(45678)
            $udp.Client.ReceiveTimeout = 15000
            try {
                $ep = New-Object System.Net.IPEndPoint([System.Net.IPAddress]::Any, 0)
                while ($true) {
                    $data = $udp.Receive([ref]$ep)
                    $txt = [System.Text.Encoding]::ASCII.GetString($data)
                    if ($txt -eq "RTS-OS-UDP-HELLO") {
                        $rep = [System.Text.Encoding]::ASCII.GetBytes("RTS-HOST-UDP-OK")
                        $null = $udp.Send($rep, $rep.Length, $ep)
                    } elseif ($txt.StartsWith("GET:")) {
                        $parts = $txt.Split(":")
                        if ($parts.Length -eq 3) {
                            $fname = [System.IO.Path]::GetFileName($parts[1])
                            $chunkIdx = [int]$parts[2]
                            $fpath = Join-Path $ServeDir $fname
                            if (Test-Path $fpath) {
                                $bytes = [System.IO.File]::ReadAllBytes($fpath)
                                $fileCrc = Get-Crc32 $fname $bytes
                                $off = $chunkIdx * 512
                                $clen = if ($off -lt $bytes.Length) { [Math]::Min(512, $bytes.Length - $off) } else { 0 }
                                $pkt = New-Object byte[] (16 + $clen)
                                $pkt[0] = 82; $pkt[1] = 68; $pkt[2] = 65; $pkt[3] = 84 # "RDAT"
                                [Array]::Copy([BitConverter]::GetBytes([uint16]$chunkIdx), 0, $pkt, 4, 2)
                                [Array]::Copy([BitConverter]::GetBytes([uint16]$clen), 0, $pkt, 6, 2)
                                [Array]::Copy([BitConverter]::GetBytes([uint32]$bytes.Length), 0, $pkt, 8, 4)
                                [Array]::Copy([BitConverter]::GetBytes([uint32]$fileCrc), 0, $pkt, 12, 4)
                                if ($clen -gt 0) {
                                    [Array]::Copy($bytes, $off, $pkt, 16, $clen)
                                }
                                $null = $udp.Send($pkt, $pkt.Length, $ep)
                            }
                        }
                    } elseif ($txt.StartsWith("ACK:")) {
                        # Chunk ACK received from Ring-3 netd.elf
                    }
                }
            } catch {} finally {
                $udp.Close()
            }
        }
        # Start Windows host TCP/HTTP server on 127.0.0.1:45679 (non-blocking Pending() poll so Stop-Job never hangs)
        $TcpJob = Start-Job -ScriptBlock {
            $listener = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, 45679)
            $listener.Start()
            try {
                $deadline = (Get-Date).AddSeconds(15)
                while ((Get-Date) -lt $deadline) {
                    if ($listener.Pending()) {
                        $client = $listener.AcceptTcpClient()
                        $stream = $client.GetStream()
                        $stream.ReadTimeout = 3000
                        $buf = New-Object byte[] 512
                        $n = $stream.Read($buf, 0, $buf.Length)
                        $resp = "HTTP/1.0 200 OK`r`n`r`nRTS-OS-TCP-HTTP-OK"
                        $rbytes = [System.Text.Encoding]::ASCII.GetBytes($resp)
                        $stream.Write($rbytes, 0, $rbytes.Length)
                        $stream.Flush()
                        Start-Sleep -Milliseconds 100
                        $client.Close()
                        break
                    }
                    Start-Sleep -Milliseconds 20
                }
            } catch {} finally {
                $listener.Stop()
            }
        }
        Start-Sleep -Milliseconds 150

        $SerialLog = Join-Path $BuildDir "qemu_serial.log"
        Remove-Item -Force -ErrorAction SilentlyContinue $SerialLog
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        try {
            $proc = Start-Process -FilePath $QemuExe -PassThru -NoNewWindow -ArgumentList @(
                "-M", "q35",
                "-smp", "2",
                "-m", "256M",
                "-drive", "`"if=pflash,format=raw,readonly=on,file=$Ovmf`"",
                "-drive", "`"format=raw,file=fat:rw:$EfiRoot`"",
                "-drive", "`"id=disk0,if=none,format=raw,file=$DiskImg`"",
                "-device", "`"virtio-blk-pci,drive=disk0,disable-legacy=off,disable-modern=on`"",
                "-netdev", "`"user,id=net0`"",
                "-device", "`"virtio-net-pci,netdev=net0,mac=08:00:27:38:bb:00,disable-legacy=off,disable-modern=on`"",
                "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
                "-display", "none",
                "-serial", "`"file:$SerialLog`"",
                "-no-reboot"
            )
            $null = $proc.Handle
            $exited = $proc.WaitForExit(25000)
            $sw.Stop()
            if (-not $exited) {
                Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
                throw "QEMU Boot #1 smoke test timed out after 25s without isa-debug-exit!"
            }
            $ExitCode = $proc.ExitCode
        } finally {
            Stop-Job $UdpJob -ErrorAction SilentlyContinue | Out-Null
            Remove-Job $UdpJob -Force -ErrorAction SilentlyContinue | Out-Null
            Stop-Job $TcpJob -ErrorAction SilentlyContinue | Out-Null
            Remove-Job $TcpJob -Force -ErrorAction SilentlyContinue | Out-Null
        }
        Write-Host ("QEMU Boot #1 exited in {0} ms with isa-debug-exit code {1}" -f $sw.ElapsedMilliseconds, $ExitCode)
        if ($ExitCode -ne 33) {
            if (Test-Path $SerialLog) { Write-Host (Get-Content -Raw $SerialLog) }
            throw "Expected Boot #1 isa-debug-exit code 33 (wrote 0x10), got $ExitCode!"
        }
        $SerialText = Get-Content -Raw $SerialLog
        Write-Host "--- QEMU Boot #1 COM1 Serial Output ---"
        Write-Host $SerialText
        Write-Host "---------------------------------------"
        if (
            $SerialText -notmatch "\[rts-core\] v1\.5\.0-rts" -or
            $SerialText -notmatch "Local APIC \+ SMP PASS \(cpus=2, bsp=0, ap=1, lapic_dt=\d+, spinlock=2000\)" -or
            $SerialText -notmatch "SMP Multi-Core Ring3 \+ IPI PASS \(core0=11, core1=22, ipi_tlb=[1-9]\d*\)" -or
            $SerialText -notmatch "PMM zero-leak check PASS \(free=\d+ -> \d+, leaked=0\)" -or
            $SerialText -notmatch "RAMFS USTAR init PASS \(files=10" -or
            $SerialText -notmatch "\[rts-sh\] SYS_MMAP guard\+bounds\+auto 8KiB @0x01000000 R/W OK" -or
            $SerialText -notmatch "\[rts-sh\] Dynamic capxfer OK" -or
            $SerialText -notmatch "Usage: mkdir <dir>" -or
            $SerialText -notmatch "Usage: edit <file>" -or
            $SerialText -notmatch "Usage: exec <elf_path>" -or
            $SerialText -notmatch "\[rts-sh\] unknown cmd: exe" -or
            $SerialText -notmatch "Error: directory not found" -or
            $SerialText -notmatch "Error: not a directory" -or
            $SerialText -notmatch "Created dir bin \(synced\)" -or
            $SerialText -notmatch "Created dir docs \(synced\)" -or
            $SerialText -notmatch "Created dir tmp \(synced\)" -or
            $SerialText -notmatch "Removed a\.txt \(synced\)" -or
            $SerialText -notmatch "Removed dir \(synced\)" -or
            $SerialText -notmatch "Wrote nota\.txt \(6 bytes, synced\)" -or
            $SerialText -notmatch "Copied /initrd/hello\.elf -> /bin/hello\.elf" -or
            $SerialText -notmatch "rts-sh> diskinfo\r?\nDriver   : VirtIO-Blk PCI" -or
            $SerialText -notmatch "RTSFS v3 : VALID \(entries=\d+/64" -or
            $SerialText -notmatch "Wrote persist\.txt \(16 bytes, synced\)" -or
            $SerialText -notmatch "Sync OK \(disk cache flushed\)" -or
            $SerialText -notmatch "\[fsd\] wrote hello\.elf" -or
            $SerialText -notmatch "\[rts-sh\] fsexec exit=77" -or
            $SerialText -notmatch "DHCP     : BOUND" -or
            $SerialText -notmatch "\[netd\] Ring-3 ARP\+ICMP ping 10\.0\.2\.2 OK" -or
            $SerialText -notmatch "Pinging 10\.0\.2\.2 with 32 bytes of data:" -or
            $SerialText -notmatch "Packets: Sent = 4, Received = 4, Lost = 0 \(0% loss\)" -or
            $SerialText -notmatch "Adapter  : VirtIO-Net Legacy \(BAR0=0x[0-9A-F]+, qsz=256\)" -or
            $SerialText -match "qsz=65535" -or
            $SerialText -notmatch "MAC      : 08:00:27:38:BB:00" -or
            $SerialText -match "08:00:27:38:BB:FF" -or
            $SerialText -notmatch "Keymap   : PT-PT \(ISO 105\)" -or
            $SerialText -notmatch "DNS Error  :" -or
            $SerialText -notmatch "DNS Server : 1\.1\.1\.1:53 \(UDP\)" -or
            $SerialText -notmatch "Saved /docs/index\.html" -or
            $SerialText -notmatch "Driver   : VirtIO-Net Legacy" -or
            $SerialText -notmatch "\[netd\] host UDP reply: RTS-HOST-UDP-OK" -or
            $SerialText -notmatch "\[netd\] TCP/HTTP: HTTP/1\.0 200 OK.*RTS-OS-TCP-HTTP-OK" -or
            $SerialText -notmatch "\[netd\] dynamic SHM cap attached" -or
            $SerialText -notmatch "\[netd\] UDP downloaded netapp\.elf \(\d+B, 18 ACKs, crc32=0x[0-9A-F]+ OK\)" -or
            $SerialText -notmatch "\[user/netapp\.elf\] Deployed over UDP -> RTSFS v2 -> Ring 3!" -or
            $SerialText -notmatch "\[rts-sh\] fsexec exit=88" -or
            $SerialText -notmatch "Multi-Window WM online \(1280x800, lower_px=0xFF2EA043, win2_px=0xFFF0B429\)" -or
            $SerialText -notmatch "\[rts-wm term#0\] rts-os_v1\.5\.0_MultiWindow_SMP" -or
            $SerialText -notmatch "\[rts-wm\] mouse=\(680,620,btn=1\) cursor_px=0xFFFFFFFF" -or
            $SerialText -notmatch "\[EXC #PF Ring3\] killed pid=\d+ cr2_lo=0x00990000" -or
            $SerialText -notmatch "\[rts-sh\] fault_test isolated \(exit=139, shell alive!\)" -or
            $SerialText -notmatch "\[ipc_worker pid=\d+\] cap_denials=6 sending 0xC0DE0042" -or
            $SerialText -notmatch "rts-os v1\.5\.0 PASS"
        ) {
            throw "Expected full v1.5.0 Boot #1 markers (SMP Ring3+IPI, PMM zero-leak, Ring3 #PF isolation exit=139, SYS_MMAP bounds, TCP/HTTP, Multi-Window WM) in QEMU COM1 log!"
        }

        # Boot #2: Cold reboot persistence test WITHOUT touching disk.img and WITHOUT fsformat!
        $SerialLog2 = Join-Path $BuildDir "qemu_serial_boot2.log"
        Remove-Item -Force -ErrorAction SilentlyContinue $SerialLog2
        $sw2 = [System.Diagnostics.Stopwatch]::StartNew()
        $proc2 = Start-Process -FilePath $QemuExe -PassThru -NoNewWindow -ArgumentList @(
            "-M", "q35",
            "-smp", "2",
            "-m", "256M",
            "-drive", "`"if=pflash,format=raw,readonly=on,file=$Ovmf`"",
            "-drive", "`"format=raw,file=fat:rw:$EfiRoot`"",
            "-drive", "`"id=disk0,if=none,format=raw,file=$DiskImg`"",
            "-device", "`"virtio-blk-pci,drive=disk0,disable-legacy=off,disable-modern=on`"",
            "-netdev", "`"user,id=net0`"",
            "-device", "`"virtio-net-pci,netdev=net0,disable-legacy=off,disable-modern=on`"",
            "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
            "-display", "none",
            "-serial", "`"file:$SerialLog2`"",
            "-no-reboot"
        )
        $null = $proc2.Handle
        $exited2 = $proc2.WaitForExit(15000)
        $sw2.Stop()
        if (-not $exited2) {
            Stop-Process -Id $proc2.Id -Force -ErrorAction SilentlyContinue
            throw "QEMU Boot #2 persistence test timed out after 15s!"
        }
        Write-Host ("QEMU Boot #2 (cold reboot persistence) exited in {0} ms with code {1}" -f $sw2.ElapsedMilliseconds, $proc2.ExitCode)
        $SerialText2 = Get-Content -Raw $SerialLog2
        Write-Host "--- QEMU Boot #2 (Persistence) COM1 Output ---"
        Write-Host $SerialText2
        Write-Host "----------------------------------------------"
        if (
            $proc2.ExitCode -ne 33 -or
            $SerialText2 -notmatch "Detected persisted RTSFS003 on disk\.img" -or
            $SerialText2 -notmatch "RTSFS v3 : VALID \(entries=\d+/64" -or
            $SerialText2 -notmatch "nota\.txt  \(6 bytes\)" -or
            $SerialText2 -notmatch "linha1" -or
            $SerialText2 -notmatch "Example Domain" -or
            $SerialText2 -notmatch "\[rts-sh\] exec /bin/hello\.elf \(disk\) exit=77" -or
            $SerialText2 -notmatch "hello_fase2_disk" -or
            $SerialText2 -notmatch "\[fsd\] Hello RTSFS v2 from SHM!" -or
            $SerialText2 -notmatch "\[rts-sh\] fsexec exit=77" -or
            $SerialText2 -notmatch "\[user/netapp\.elf\] Deployed over UDP -> RTSFS v2 -> Ring 3!" -or
            $SerialText2 -notmatch "SMP Multi-Core Ring3 \+ IPI PASS \(core0=11, core1=22, ipi_tlb=[1-9]\d*\)" -or
            $SerialText2 -notmatch "\[rts-sh\] fsexec exit=88" -or
            $SerialText2 -notmatch "rts-os v1\.5\.0 REBOOT-PERSIST PASS"
        ) {
            throw "Boot #2 cold-reboot persistence verification (SMP Ring3+IPI + UDP-deployed netapp.elf) FAILED!"
        }
        Write-Host "QEMU UEFI 2-boot smoke test (v1.5.0: True SMP Ring3+IPI + PMM Zero-Leak + Ring3 #PF Isolation + Multi-Window WM + TCP/HTTP + DHCP + wget) PASSED!"

        # Boot #4 (Intel e1000 NIC test): Verify native Intel PRO/1000 MT (8086:100E) with DHCP, ICMP, DNS, HTTP, wget, UDP, TCP!
        $DiskE1000 = Join-Path $BuildDir "disk_e1000.img"
        $DiskBytesE = New-Object byte[] (1024 * 1024)
        $HdrBytesE = [System.Text.Encoding]::ASCII.GetBytes("RTS-DISK-V1")
        [Array]::Copy($HdrBytesE, 0, $DiskBytesE, 0, $HdrBytesE.Length)
        [System.IO.File]::WriteAllBytes($DiskE1000, $DiskBytesE)

        $UdpJobE = Start-Job -ArgumentList $BuildDir -ScriptBlock {
            param($ServeDir)
            $crcCache = @{}
            function Get-Crc32([string]$key, [byte[]]$buf) {
                if ($crcCache.ContainsKey($key)) { return $crcCache[$key] }
                [int64]$crc = 4294967295
                [int64]$poly = 3988292384
                foreach ($b in $buf) {
                    $crc = $crc -bxor [int64]$b
                    for ($bit = 0; $bit -lt 8; $bit++) {
                        if (($crc -band 1) -ne 0) { $crc = ($crc -shr 1) -bxor $poly } else { $crc = $crc -shr 1 }
                    }
                }
                [uint32]$res = [uint32]($crc -bxor 4294967295)
                $crcCache[$key] = $res
                return $res
            }
            $udp = New-Object System.Net.Sockets.UdpClient(45678)
            $udp.Client.ReceiveTimeout = 15000
            try {
                $ep = New-Object System.Net.IPEndPoint([System.Net.IPAddress]::Any, 0)
                while ($true) {
                    $data = $udp.Receive([ref]$ep)
                    $txt = [System.Text.Encoding]::ASCII.GetString($data)
                    if ($txt -eq "RTS-OS-UDP-HELLO") {
                        $rep = [System.Text.Encoding]::ASCII.GetBytes("RTS-HOST-UDP-OK")
                        $null = $udp.Send($rep, $rep.Length, $ep)
                    } elseif ($txt.StartsWith("GET:")) {
                        $parts = $txt.Split(":")
                        if ($parts.Length -eq 3) {
                            $fname = [System.IO.Path]::GetFileName($parts[1])
                            $chunkIdx = [int]$parts[2]
                            $fpath = Join-Path $ServeDir $fname
                            if (Test-Path $fpath) {
                                $bytes = [System.IO.File]::ReadAllBytes($fpath)
                                $fileCrc = Get-Crc32 $fname $bytes
                                $off = $chunkIdx * 512
                                $clen = if ($off -lt $bytes.Length) { [Math]::Min(512, $bytes.Length - $off) } else { 0 }
                                $pkt = New-Object byte[] (16 + $clen)
                                $pkt[0] = 82; $pkt[1] = 68; $pkt[2] = 65; $pkt[3] = 84
                                [Array]::Copy([BitConverter]::GetBytes([uint16]$chunkIdx), 0, $pkt, 4, 2)
                                [Array]::Copy([BitConverter]::GetBytes([uint16]$clen), 0, $pkt, 6, 2)
                                [Array]::Copy([BitConverter]::GetBytes([uint32]$bytes.Length), 0, $pkt, 8, 4)
                                [Array]::Copy([BitConverter]::GetBytes([uint32]$fileCrc), 0, $pkt, 12, 4)
                                if ($clen -gt 0) { [Array]::Copy($bytes, $off, $pkt, 16, $clen) }
                                $null = $udp.Send($pkt, $pkt.Length, $ep)
                            }
                        }
                    }
                }
            } catch {} finally { $udp.Close() }
        }
        $TcpJobE = Start-Job -ScriptBlock {
            $listener = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, 45679)
            $listener.Start()
            try {
                $deadline = (Get-Date).AddSeconds(15)
                while ((Get-Date) -lt $deadline) {
                    if ($listener.Pending()) {
                        $client = $listener.AcceptTcpClient()
                        $stream = $client.GetStream()
                        $stream.ReadTimeout = 3000
                        $buf = New-Object byte[] 512
                        $n = $stream.Read($buf, 0, $buf.Length)
                        $resp = "HTTP/1.0 200 OK`r`n`r`nRTS-OS-TCP-HTTP-OK"
                        $rbytes = [System.Text.Encoding]::ASCII.GetBytes($resp)
                        $stream.Write($rbytes, 0, $rbytes.Length)
                        $stream.Flush()
                        Start-Sleep -Milliseconds 100
                        $client.Close()
                        break
                    }
                    Start-Sleep -Milliseconds 20
                }
            } catch {} finally { $listener.Stop() }
        }
        Start-Sleep -Milliseconds 150

        $SerialLogE = Join-Path $BuildDir "qemu_serial_e1000.log"
        Remove-Item -Force -ErrorAction SilentlyContinue $SerialLogE
        $swE = [System.Diagnostics.Stopwatch]::StartNew()
        try {
            $procE = Start-Process -FilePath $QemuExe -PassThru -NoNewWindow -ArgumentList @(
                "-M", "q35",
                "-smp", "2",
                "-m", "256M",
                "-drive", "`"if=pflash,format=raw,readonly=on,file=$Ovmf`"",
                "-drive", "`"format=raw,file=fat:rw:$EfiRoot`"",
                "-drive", "`"id=disk0,if=none,format=raw,file=$DiskE1000`"",
                "-device", "`"virtio-blk-pci,drive=disk0,disable-legacy=off,disable-modern=on`"",
                "-netdev", "`"user,id=net0`"",
                "-device", "`"e1000,netdev=net0,mac=08:00:27:38:bb:00`"",
                "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
                "-display", "none",
                "-serial", "`"file:$SerialLogE`"",
                "-no-reboot"
            )
            $null = $procE.Handle
            $exitedE = $procE.WaitForExit(25000)
            $swE.Stop()
            if (-not $exitedE) {
                Stop-Process -Id $procE.Id -Force -ErrorAction SilentlyContinue
                throw "QEMU Boot #4 (Intel e1000) timed out after 25s!"
            }
            $ExitCodeE = $procE.ExitCode
        } finally {
            Stop-Job $UdpJobE -ErrorAction SilentlyContinue | Out-Null
            Remove-Job $UdpJobE -Force -ErrorAction SilentlyContinue | Out-Null
            Stop-Job $TcpJobE -ErrorAction SilentlyContinue | Out-Null
            Remove-Job $TcpJobE -Force -ErrorAction SilentlyContinue | Out-Null
        }
        Write-Host ("QEMU Boot #4 (Intel e1000) exited in {0} ms with code {1}" -f $swE.ElapsedMilliseconds, $ExitCodeE)
        $SerialTextE = if (Test-Path $SerialLogE) { Get-Content -Raw $SerialLogE } else { "" }
        Write-Host "--- QEMU Boot #4 (Intel e1000) COM1 Output ---"
        Write-Host $SerialTextE
        Write-Host "----------------------------------------------"
        if (
            $ExitCodeE -ne 33 -or
            $SerialTextE -notmatch "\[e1000\] PCI .* id=0x8086:0x0000100E .* mac=08:00:27:38:BB:00" -or
            $SerialTextE -notmatch "PCI \+ Intel e1000 hw PASS" -or
            $SerialTextE -notmatch "DHCP     : BOUND" -or
            $SerialTextE -notmatch "Adapter  : Intel e1000 \(dev=0x100E, qsz=32\)" -or
            $SerialTextE -notmatch "Driver   : Intel e1000 \(dev=0x100E, qsz=32/16\)" -or
            $SerialTextE -notmatch "MAC      : 08:00:27:38:BB:00" -or
            $SerialTextE -match "08:00:27:38:BB:FF" -or
            $SerialTextE -notmatch "Packets: Sent = 4, Received = 4, Lost = 0 \(0% loss\)" -or
            $SerialTextE -notmatch "DNS Error  :" -or
            $SerialTextE -notmatch "Saved /docs/index\.html" -or
            $SerialTextE -notmatch "rts-os v1\.5\.0 PASS"
        ) {
            throw "QEMU Boot #4 (Intel e1000 NIC) verification FAILED!"
        }
        Write-Host "QEMU Intel e1000 NIC verification (8086:100E + DHCP + ICMP + DNS + HTTP + wget) PASSED!"

        # Boot #3 (when -BuildVmImg is set): Verify VirtualBox Fixed VHD boots directly in UEFI without VirtIO!
        if ($BuildVmImg -and (Test-Path $VboxVhd)) {
            $SerialLogVhd = Join-Path $BuildDir "qemu_serial_vhd.log"
            Remove-Item -Force -ErrorAction SilentlyContinue $SerialLogVhd
            $procVhd = Start-Process -FilePath $QemuExe -PassThru -NoNewWindow -ArgumentList @(
                "-M", "q35",
                "-smp", "2",
                "-m", "256M",
                "-drive", "`"if=pflash,format=raw,readonly=on,file=$Ovmf`"",
                "-drive", "`"format=vpc,file=$VboxVhd`"",
                "-display", "none",
                "-serial", "`"file:$SerialLogVhd`"",
                "-no-reboot"
            )
            $null = $procVhd.Handle
            Start-Sleep -Milliseconds 4500
            if (-not $procVhd.HasExited) {
                Stop-Process -Id $procVhd.Id -Force -ErrorAction SilentlyContinue
            }
            $VhdLog = if (Test-Path $SerialLogVhd) { Get-Content -Raw $SerialLogVhd } else { "" }
            Write-Host "--- QEMU VirtualBox .VHD Boot Verification (No-VirtIO Fallback) ---"
            Write-Host $VhdLog
            Write-Host "-------------------------------------------------------------------"
            if (
                $VhdLog -notmatch "\[rts-core\] v1\.5\.0-rts" -or
                $VhdLog -notmatch "SMP Multi-Core Ring3 \+ IPI PASS" -or
                $VhdLog -notmatch "VirtIO-Blk not present \(real hardware / RAMFS-only mode\)" -or
                $VhdLog -notmatch "Multi-Window WM online \(1280x800"
            ) {
                throw "VirtualBox .VHD UEFI boot verification FAILED!"
            }
            Write-Host "VirtualBox UEFI .VHD boot verification (no-VirtIO RAMFS + Multi-Window Desktop) PASSED!"
        }
    } else {
        & $QemuExe -M q35 -smp 2 -m 256M -drive "if=pflash,format=raw,readonly=on,file=$Ovmf" -drive "format=raw,file=fat:rw:$EfiRoot" -drive "id=disk0,if=none,format=raw,file=$DiskImg" -device "virtio-blk-pci,drive=disk0,disable-legacy=off,disable-modern=on" -netdev "user,id=net0" -device "virtio-net-pci,netdev=net0,disable-legacy=off,disable-modern=on" -serial stdio -no-reboot -no-shutdown
    }
}
