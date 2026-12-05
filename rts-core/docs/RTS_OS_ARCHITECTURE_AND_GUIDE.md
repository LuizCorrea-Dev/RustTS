# `rts-os` (`rts-core v1.5.0-rts`) — Guia de Arquitetura, Implementações, Testes e Modo de Uso

O **`rts-os`** é um sistema operacional microkernel *capability-based* (Zero Ambient Authority) escrito **100% em RustTS puro (`.rts`)**, compilado diretamente para `x86_64` freestanding (`--target=baremetal-x86_64` e `--target=userspace-x86_64`) via LLVM/LLD com **W^X estrito** e **0 instruções XMM/SSE** em todos os binários.

---

## 1. Mapa Completo dos Módulos (Kernel `rts-core/kernel/`)

### Boot & Console
- [kernel_main.rts](../kernel/boot/kernel_main.rts): Ponto de entrada `@kernel_entry` em *higher-half* (`0xffffffff80000000`). Inicializa UART (com timeout anti-travamento), GDT/IDT/TSS64, PMM, VMM, Local APIC + SMP, PIC/PIT/PS2, delega os self-tests para `tests.selftest`, detecta armazenamento (VirtIO-Blk ou AHCI SATA Porta 1+) e rede (VirtIO-Net ou Intel e1000), inicializa pool SHM/GOP e lança `rts-sh.elf`.
- [fb_console.rts](../kernel/boot/fb_console.rts): Console gráfico bitmap 8×8 (95 glifos ASCII `32..126`) sobre o framebuffer UEFI GOP. Pausa automaticamente quando `fb_del[0].wm_exclusive == true`.
- [pmm.rts](../kernel/boot/pmm.rts): Gerenciador de Memória Física por bitmap de frames de 4 KiB construído a partir do mapa de memória Limine, com alocador unitário (`pmm_alloc_frame`) e contíguo para DMA/SHM (`pmm_alloc_contiguous`).
- [shell.rts](../kernel/boot/shell.rts): Shell de diagnóstico Ring 0 usado no self-test PS/2 (`help`, `mem`, `ticks`, `tasks`, `ls`, `cat`, `exec`).

### Arquitetura `x86_64` & SMP
- [apic_smp.rts](../kernel/arch/apic_smp.rts): Driver Local APIC 32-bit volátil (MSR `0x1B`, SVR `0x1FF`, `TPR=0`, calibração de 10 ms via PIT Canal 2), roteamento IOAPIC (`0xFEC00000` — GSI `0/2` timer 100 Hz, GSI `1` teclado, GSI `12` mouse), bring-up do Core 1 (AP #1) via `LIMINE_MP_REQUEST`, spinlock de hardware (`lock cmpxchg`) e **IPI de TLB Shootdown** (vetor `0xFE`).
- [pic.rts](../kernel/arch/pic.rts): Controlador dual Intel 8259A (remapeamento e mascaramento limpo ao migrar para IOAPIC).
- [pit.rts](../kernel/arch/pit.rts): Timer 8254 programado a 100 Hz (fonte única de ticks no vetor `0x20` via IOAPIC GSI `0/2`).
- [ps2_kbd.rts](../kernel/arch/ps2_kbd.rts): Driver PS/2 Keyboard (Scan Code Set 1, layouts **US ANSI** e **PT-PT ISO 105**, suporte a `AltGr`/Ctrl/setas, ring buffer lock-free SPSC de **1024 bytes**).
- [ps2_mouse.rts](../kernel/arch/ps2_mouse.rts): Inicialização limpa do controlador i8042 (`0xAD`/`0xA7`, flush, `cfg = 0x43`, `0xAE`/`0xA8`, `0xF6`/`0xF4`), drenagem unificada `ps2_drain_i8042` (16 bytes por IRQ/poll) e decodificador de pacotes de 3 bytes.

### Memória, ABI, Syscalls, Segurança & IPC
- [vmm.rts](../kernel/mm/vmm.rts): Paginação 4-level x86_64 (PML4/PDPT/PD/PT), `IA32_EFER.NXE`, W^X estrito, clonagem de PML4 por processo (`vmm_clone_kernel_pml4`), validação de buffers de usuário e bit 9 `PTE_OS_FOREIGN` para proteger SHM/MMIO em `vmm_free_user_pml4`.
- [shm.rts](../kernel/mm/shm.rts): Pool de 8 regiões de Memória Compartilhada zero-copy (`shm0` 64 KiB, `shm1` 4 KiB, `shm2..7` dinâmicas via `SYS_SHM_CREATE`).
- [constants.rts](../kernel/abi/constants.rts): Fonte única de verdade das constantes de syscall (`1..10`, `14`, `20..42`, `60`), limites canônicos e timeout da UART.
- [dispatch.rts](../kernel/syscall/dispatch.rts): Roteador central de todas as syscalls Ring 3 com validação CSpace, spinlock SMP em `SYS_WRITE`, guarda de colisão `PTE_PRESENT` + auto-VA em `SYS_MMAP`, e troca segura de `CR3` antes da liberação da PML4 em `SYS_EXIT`.
- [cspace.rts](../kernel/sec/cspace.rts): Tabela de capacidades em runtime (8 processos × 24 handles) com atenuação obrigatória na delegação.
- [ipc.rts](../kernel/ipc/ipc.rts): 16 canais FIFO bloqueantes (`PROC_BLOCKED_IPC`) com suporte a alocação dinâmica (`ipc_alloc_channel`) e transferência de capacidades (`ipc_send_cap` / `ipc_pop_msg_cap`).

### Escalonador, Loader, Drivers & Testes
- [proc.rts](../kernel/sched/proc.rts) & [sched.rts](../kernel/sched/sched.rts): Tabela `ProcSlot` (`RUNNABLE`, `BLOCKED_READ`, `BLOCKED_WAIT`, `BLOCKED_IPC`, `EXITED`) e preempção por IRQ0 com `TrapFrame` unificado de 160 bytes.
- [elf_loader.rts](../kernel/user/elf_loader.rts): Carregador freestanding ELF64 (`ET_EXEC`) com segmentos `PT_LOAD` W^X e página guarda de pilha.
- [fb_delegate.rts](../kernel/user/fb_delegate.rts): Delegação exclusiva de até 16 MiB (4096 págs) do framebuffer GOP + leitura do mouse PS/2 para `rts-wm.elf`.
- [ramfs.rts](../kernel/fs/ramfs.rts): Leitor POSIX USTAR para o `initrd.tar` carregado pelo Limine.
- [pci.rts](../kernel/drivers/pci.rts), [virtio_blk.rts](../kernel/drivers/virtio_blk.rts), [ahci.rts](../kernel/drivers/ahci.rts), [virtio_net.rts](../kernel/drivers/virtio_net.rts), [e1000.rts](../kernel/drivers/e1000.rts): Enumeração PCI e drivers nativos de armazenamento (VirtIO-Blk PCI + AHCI SATA Porta 1+) e rede L2 (VirtIO-Net Legacy + Intel PRO/1000 `8086:100E`/`100F`/`10D3`).
- [selftest.rts](../kernel/tests/selftest.rts): Suíte de auto-testes de boot (PMM, VMM/W^X, Ring-3 SYSCALL, RAMFS/ELF64, Preempção e SMP Ring-3 + IPI).

---

## 2. Espaço de Usuário (Servidores & Apps Ring 3 em `rts-core/user/`)

| Binário | Código-Fonte | Papel no `rts-os` |
| :--- | :--- | :--- |
| `rts-sh.elf` | [rts_sh.rts](../user/rts_sh/rts_sh.rts) | Shell interativo com 16 handles explícitos na CSpace, parser tokenizado com `Usage:`/erros explícitos, editor de texto (`edit`) e orquestração de `fsd`, `netd` e `rts-wm` |
| `fsd.elf` | [fsd.rts](../user/fsd/fsd.rts) | Servidor de sistema de arquivos persistente **`RTSFS v3`** em Ring 3 (64 entradas, diretórios hierárquicos, migração v2→v3, flush automático, SHM 64 KiB) |
| `netd.elf` | [netd.rts](../user/netd/netd.rts) | Pilha de rede inteira em Ring 3: Ethernet + ARP + IPv4 + ICMP + UDP confiável (ACK + CRC32) + **DHCPv4** + **DNS** (com erros explícitos) + **TCP/HTTP** + **`wget`** |
| `rts-wm.elf` | [rts_wm.rts](../user/rts_wm/rts_wm.rts) | Compositor multi-janela responsivo (`1024×768` / `1280×800+`, GOP exclusivo): Terminal `64×36` com scroll + System Monitor ao vivo (`VirtIO`/`e1000`, `AHCI`/`VirtIO-Blk`) + **File Manager GUI** (`[Files]`), Z-order, drag, botões `[X]`/`[_]`, taskbar e cursor PS/2 |
| `ipc_worker.elf` | [ipc_worker.rts](../user/ipc_worker/ipc_worker.rts) | Validador de segurança: executa 6 sondas de negação `CAP_EACCES` e envia mensagem IPC autenticada |
| `hello.elf` | [hello.rts](../user/hello/hello.rts) | ELF64 de teste (tenta vazar `0xFFFFFFFF80000000` bloqueado pelo kernel; roda de RAMFS e `RTSFS v3`, `exit=77`) |
| `proc_a.elf` / `proc_b.elf` | [proc_a.rts](../user/proc_a/proc_a.rts) / [proc_b.rts](../user/proc_b/proc_b.rts) | Processos de teste de isolamento PML4, preempção por timer e execução paralela nos 2 núcleos SMP (`exit=11`/`22`) |
| `fault_test.elf` | [fault_test.rts](../user/fault_test/fault_test.rts) | Teste destrutivo de `#PF` em Ring 3 (`0x00990000` não-mapeado): kernel encerra só o processo (`exit=139`) mantendo o SO intacto |
| `netapp.elf` | [netapp.rts](../user/netapp/netapp.rts) | **Fora do `initrd.tar`**: baixado pela rede via `netget netapp.elf` (UDP ACK+CRC32), gravado no `disk.img` e executado (`exit=88`) |

---

## 3. Testes Automatizados (`-SmokeTestQemu`)

O script [build_and_verify.ps1](../scripts/build_and_verify.ps1) executa validação completa em **4 camadas**:
1. **Verificação estática de ELF64:** valida `PT_LOAD` sem segmentos `W+X` e **0 instruções `xmm`/`ymm`/`zmm`** em todos os **10 ELFs** de usuário e no `rts-core.elf`.
2. **Boot #1 no QEMU UEFI (`-M q35 -smp 2 -m 256M`):**
   - Exceções IDT (`#BP`), PMM (com verificação `leaked=0`), VMM/NXE/W^X, Local APIC + calibração PIT Ch2 + IOAPIC + SMP AP #1 + spinlock `lock cmpxchg` (`2000`), Timer IRQ 100 Hz, PS/2 + Shell, Context Switch, Ring-3 SYSCALL, RAMFS + `hello.elf`, Preempção Ring-3, **Execução Paralela SMP Ring-3 (Core 0 || Core 1) + IPI TLB Shootdown (`0xFE`)**.
   - `SYS_MMAP` (rejeição de colisão sobre pilha `0x00800000`, higher-half e overflow + alocação automática `@0x01000000` com `CAP_FACTORY`), `capxfer` (rejeição de payload > 48 bits + transferência dinâmica), `faulttest` (`#PF` em Ring 3 isolado com `exit=139`).
   - `RTSFS v3` (`fsformat`, `mkdir`, `cd`, `pwd`, `write`, `cp`, `ls`, `cat`, `rm`, `rmdir`, `exec`, `sync`, `diskinfo`, além de `Usage:` e erros explícitos para argumentos ausentes ou comandos inválidos).
   - Rede Ring 3 (`dhcp`, `netping` 4× ARP+ICMP, `netinfo`, `dns` válido + `NXDOMAIN`, `httpget`, `wget` gravando no RTSFS v3, `netudp`, `nethttp`, `netget netapp.elf` com 18 ACKs + CRC32 → `RTSFS v3` → `fsexec netapp.elf`).
   - Compositor `rts-wm.elf` multi-janela responsivo (`1024×768` / `1280×800+` + readback em `row 697` e mouse `(680,620)`).
   - **6 negações `CAP_EACCES`** no `ipc_worker.elf` + desligamento limpo de todos os servidores.
3. **Boot #2 (Cold Reboot Persistence):** reinicia o QEMU **sem formatar nem zerar `disk.img`** e **sem servidor de rede**, comprovando que diretórios (`/bin`, `/docs`), arquivos (`nota.txt`, `index.html` baixado via `wget`, `persist.txt`), `hello.elf` (`exit=77`) e `netapp.elf` (`exit=88`) sobrevivem intactos no disco.
4. **Boot #4 (Intel e1000 NIC):** executa a suíte completa com `-device e1000` (`0x8086:0x100E`), validando detecção nativa, MAC real, DHCP, ICMP 4/4, DNS, HTTP, `wget`, UDP e TCP.
5. **Boot #3 (VirtualBox `.vhd` Direct UEFI Boot com `-BuildVmImg`):** valida o boot direto de `rts-core\build\rts-os-vbox.vhd` sem VirtIO (fallback RAMFS + detecção de `e1000e 0x10D3` + Desktop Multi-Janela `rts-wm.elf`).

---

## 4. Modo de Uso

### Compilar e rodar a suíte completa de 2 boots no QEMU (`-smp 2`)
```powershell
powershell -ExecutionPolicy Bypass -File rts-core\scripts\build_and_verify.ps1 -SmokeTestQemu
```

### Rodar em modo interativo com Desktop Ring 3 (`1280×800`, teclado + mouse PS/2)
```powershell
powershell -ExecutionPolicy Bypass -File rts-core\scripts\build_and_verify.ps1 -RunQemu
```

### Gerar Imagem `.vhd` UEFI Bootável para VirtualBox (`-BuildVmImg`)
```powershell
powershell -ExecutionPolicy Bypass -File rts-core\scripts\build_and_verify.ps1 -BuildVmImg
```
Gera `rts-core\build\rts-os-vbox.vhd` (disco fixo 36 MiB com UUID determinístico, MBR ESP `0xEF`, FAT32 com LFN e rodapé VHD padrão Connectix) e preserva/cria `rts-core\build\rts-data-vbox.vhd` (16 MiB dedicado para `RTSFS v3`). Perfil validado no VirtualBox:
1. **Sistema:** **Other 64-bit**, `512 MB` RAM, `2 CPUs` (SMP), **Habilitar EFI**, **Habilitar I/O APIC**, **Mouse PS/2**, **Ordem de boot: apenas Disco Rígido**.
2. **Ecrã:** `32 MB` VRAM, Controlador de gráficos **`VBoxSVGA`**.
3. **Armazenamento:** Controladora SATA (`IntelAhci`):
   - **Porta SATA 0:** `rts-core\build\rts-os-vbox.vhd` (boot UEFI/FAT32 — nunca modificado pelo RTSFS).
   - **Porta SATA 1:** `rts-core\build\rts-data-vbox.vhd` (armazenamento persistente `RTSFS v3` via driver nativo `ahci.rts`).
4. **Rede:** Adaptador 1 em **NAT** com **Intel PRO/1000 MT Desktop (`82540EM` / `0x100E`, padrão do VirtualBox)** ou **Rede Paravirtualizada (`virtio-net`)** — ambos autodetectados no boot pelo kernel.
5. **Serial (opcional):** Porta 1 (`COM1`, `0x3F8`, IRQ 4) gravando em arquivo `rts-core\build\vbox_serial.log`.
6. Inicie a VM — o `rts-os` sobe em `1024×768` direto no Desktop Multi-Janela interativo (`rts-wm.elf` + `rts-sh.elf` + `fsd.elf`) com teclado PT-PT/US e mouse PS/2!

### Gerar o Kit UEFI para Pendrive USB (Hardware Real)
```powershell
powershell -ExecutionPolicy Bypass -File rts-core\scripts\build_and_verify.ps1 -BuildUsbImg
```
Copie todo o conteúdo de `rts-core\build\usb_root\` para a raiz de um pendrive formatado em **FAT32**, desative o **Secure Boot** na UEFI e dê boot pelo pendrive (o kernel detecta a ausência de VirtIO e sobe direto em RAMFS + Desktop Ring 3 sem tocar nos SSDs internos).

### Principais Comandos do Shell Ring 3 (`rts-sh.elf`)
- **Disco (`RTSFS v3` via `fsd.elf`):** `diskinfo`, `pwd`, `cd [dir]`, `mkdir <dir>`, `rmdir <dir>`, `ls [dir]`, `cat <arq>`, `write <arq> <texto>`, `rm <arq>`, `cp <orig> <dest>`, `edit <arq>`, `exec <elf>`, `sync`, `fsformat`.
- **Rede (`netd.elf`):** `dhcp`, `netping [ip]`, `netinfo`, `dns <host>`, `httpget <host> [path]`, `wget <host> <path> <arq_local>`, `netudp`, `nethttp`, `netget <elf>`.
- **Terminal & Desktop (`rts-wm.elf`):** `clear`, `cls`, `keymap [pt|us]`, `wmstart`, `wmprint <texto>`, `wmmouse`.
- **Sistema & Segurança:** `help`, `caps`, `mmaptest`, `capxfer`, `faulttest`, `ipc`, `exit`.
