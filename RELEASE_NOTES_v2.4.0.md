# RustTS v2.4.0-rts — Bare-Metal OS-Dev Targets (`x86_64` / `aarch64`), Monomorfização de Genéricos & Microkernel `rts-core` / `rts-os`

> **Tag:** `v2.4.0` (`v2.4.0-rts`) | **Compilador:** `rtsc 2.4.0-rts` | **Testes:** `107/107 PASS` (`cargo test`) + 4-Boot QEMU + VirtualBox Real

A **RustTS `v2.4.0-rts`** marca a entrada definitiva da linguagem no desenvolvimento de **sistemas operacionais e firmware bare-metal freestanding**, introduzindo 5 atributos bare-metal, 7 capacidades físicas de CPU/MMU/MMIO/PortIO/Syscall, monomorfização de genéricos em tempo de compilação (`src/monomorphize.rs`), os novos targets `--target=baremetal-x86_64`, `--target=userspace-x86_64` e `--target=baremetal-aarch64` (com `W^X strict` e `0 XMM/SSE`), correção crítica de extensão sem sinal (`zext`) em colunas SoA no backend `--llvm`, e o **primeiro sistema operacional microkernel completo escrito 100% em `.rts` puro**: [`rts-core/`](./rts-core/docs/KERNEL_DOCUMENTATION.md) (`rts-os v1.5.0-rts`).

---

## 1. Modificações na Linguagem e no Compilador (`rtsc 2.4.0-rts`)

### 1.1 Novos Atributos Bare-Metal (`src/lexer.rs`, `src/ast.rs`, `src/parser.rs`, `src/sema.rs`, `src/codegen_llvm.rs`)
- **`@kernel_entry`**: marca o ponto de entrada freestanding do kernel (`kernel_main`), conectando-o ao stub `_start` gerado pelo compilador com handoff do protocolo Limine v8 (framebuffer GOP, mapa de memória, HHDM, módulo `initrd.tar` e SMP MP Request).
- **`@link_section(".text.boot")`**: posiciona funções ou símbolos em seções ELF/COFF explícitas do linker script (ex.: início do segmento `r-x` higher-half em `0xFFFFFFFF80001000`).
- **`@interrupt_handler` / `@interrupt_handler(vector = 0x20)`**: gera trampolins e prólogos/epílogos de interrupção/exceção x86_64 com salvamento de registradores e retorno seguro via `iretq`.
- **`@panic_handler`**: registra o tratador freestanding global de pânico do runtime bare-metal (`rts_panic_handler`).
- **`@align(N)`**: controla alinhamento explícito em bytes para funções e estruturas críticas de hardware (ex.: páginas 4096 B, tabelas IDT/GDT).

### 1.2 Novos Targets Freestanding (`src/main.rs`, `src/codegen_llvm.rs`)
- **`--target=baremetal-x86_64`**: emite objetos ELF64 freestanding (`x86_64-unknown-none-elf`, `-ffreestanding -fno-builtin -mno-red-zone -mcmodel=kernel -mno-mmx -mno-sse -mno-sse2`), garantindo **0 instruções XMM/SSE** e **W^X estrito**.
- **`--target=userspace-x86_64`**: compila executáveis ELF64 independentes em Ring 3 (`0x00400000`, `0 XMM/SSE`, W^X estrito) com entrada limpa e invocação direta de `syscall`.
- **`--target=baremetal-aarch64`**: suporte inicial bare-metal para `aarch64-unknown-none-elf`.

### 1.3 Novas Capacidades de Hardware Bare-Metal (`cap`)
- **`cap CpuControl`**: controle privilegiado de CPU (`cli`, `sti`, `hlt`, `barrier`, MSRs `STAR`/`LSTAR`/`SFMASK`/`EFER`, `SYSCALL`, troca de pilhas/frames Ring 0 ↔ Ring 3).
- **`cap InterruptTable`**: registro de vetores de exceção (`#DE`, `#BP`, `#DF`, `#GP`, `#PF`) e IRQs na IDT64.
- **`cap PageTableRoot`**: gerência da MMU/PML4 (`switch_root_phys`, `invlpg`, acesso físico seguro via HHDM e leitura/escrita virtual validada).
- **`cap PortIO<BASE>`**: acesso tipado e isolado por endereço base a portas de E/S x86 (`in_u8/16/32`, `out_u8/16/32`).
- **`cap MmioRegion<VA>`**: leitura e escrita volátil tipada (`read_u8/16/32/64_volatile`, `write_u8/16/32/64_volatile`) em janelas MMIO mapeadas (LAPIC, IOAPIC, AHCI, Intel e1000, SHM, Framebuffer).
- **`cap Framebuffer`**: acesso direto ao framebuffer gráfico UEFI GOP.
- **`cap UserSyscall`**: interface Ring 3 (`sys.call`, `sys.call_str`, `sys.write`, `sys.get_ticks`, `sys.get_pid`, `sys.exit`).

### 1.4 Monomorfização de Genéricos & Correções no Backend LLVM (`src/monomorphize.rs`, `src/codegen_llvm.rs`)
- **Monomorfização de Genéricos (`src/monomorphize.rs`):** suporte a parâmetros de tipo (`type_params`) em funções e structs com especialização *zero-cost* em tempo de compilação.
- **Fix Crítico de `zext` em Colunas SoA (`is_expr_unsigned` em `src/codegen_llvm.rs`):** acessos a campos `u8`/`u16`/`u32` de colunas `@component` (ex.: `vnet_state[0].mac4`, `rx_qsz`) agora emitem `zext` em vez de `sext`, eliminando extensão de sinal indevida quando o bit mais significativo está ativo (`0xBB` → `0xFF`, `0xFFFF` → `65535`).
- **Restauração e Paridade da Suíte Completa (`cargo test`):** **107/107 testes aprovados** (incluindo testes de bare-metal x86_64, Limine, Ring-3 `SYSCALL`, `UserSyscall` e paridade C99/`--llvm`).

---

## 2. Sistema Operacional de Referência 100% em RustTS (`rts-core/` — `rts-os v1.5.0-rts`)

O repositório agora inclui o microkernel completo [`rts-core/`](./rts-core/docs/KERNEL_DOCUMENTATION.md), validado em **QEMU (4 boots automatizados)** e **VirtualBox real (UEFI + AHCI + Intel e1000)**:
- **Microkernel Ring 0 (`rts-core/kernel/`, 26 módulos `.rts`):** higher-half `x86_64`, GDT/TSS64/IDT, PMM bitmap zero-leak (`leaked=0`), VMM PML4 (`W^X` + `NXE` + `PTE_OS_FOREIGN`), Local APIC + IOAPIC + SMP 2 núcleos (BSP + AP #1 + IPI TLB shootdown), PS/2 teclado (**PT-PT ISO 105** & **US ANSI**, 1024 B) + mouse, CSpace (24 handles/processo, *Zero Ambient Authority*), IPC síncrono com transferência atenuada de capacidades, SHM zero-copy, ELF64 loader, drivers nativos **PCI, AHCI SATA, VirtIO-Blk, VirtIO-Net e Intel PRO/1000 (`e1000` `8086:100E/100F/10D3`)**.
- **Servidores e Apps Ring 3 (`rts-core/user/`, 10 binários `.rts`):**
  - `rts-sh.elf`: shell interativo com parser tokenizado, `Usage:`/erros explícitos (`CAP_EACCES`, `FS_ERR_*`) e editor de texto interativo (`edit` com `Ctrl+S`/`Ctrl+Q`).
  - `fsd.elf`: servidor de sistema de arquivos persistente **RTSFS v3** (64 entradas, diretórios hierárquicos, migração v2 → v3, flush automático).
  - `netd.elf`: pilha TCP/IP completa em Ring 3 (**Ethernet, ARP, IPv4, ICMP 4×, UDP ACK+CRC32, DHCPv4 real + fallback estático, DNS com `NXDOMAIN`, TCP/HTTP e `wget`**).
  - `rts-wm.elf`: compositor gráfico multi-janela (`1024×768` / `1280×800+`) com Terminal, System Monitor ao vivo, File Manager GUI (`[Files]` com preview e `[Run]`), Z-order, drag e taskbar.

---

## 3. Como Instalar e Testar

```bash
git clone https://github.com/LuizCorrea-Dev/RustTS.git
cd RustTS
cargo test
# 107 passed; 0 failed

cargo install --path . --force
rtsc --version
# rtsc 2.4.0-rts

# Compilar e validar o microkernel rts-core (4 boots QEMU + VHDs VirtualBox)
powershell -ExecutionPolicy Bypass -File rts-core\scripts\build_and_verify.ps1 -SmokeTestQemu -BuildVmImg
```
