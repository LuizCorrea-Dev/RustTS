# Documentação Completa do Microkernel `rts-core` e Sistema `rts-os` (`v1.5.0-rts`)

Este documento é o **relatório técnico e guia didático oficial** de tudo o que foi construído dentro de `rts-core/` e suas subpastas — um microkernel **100% puro RustTS** (`x86_64`, higher-half, boot UEFI via Limine v8), baseado em capacidades (*Zero Ambient Authority*), com isolamento Ring 0 / Ring 3, SMP multi-core real, sistema de arquivos persistente RTSFS v3, pilha TCP/IP em espaço de usuário e compositor gráfico multi-janela.

---

## 1. Visão Geral da Arquitetura

O `rts-core` segue uma arquitetura de **microkernel com segurança por capacidades**:

- **Ring 0 (Kernel — `rts-core.elf`):** responsável apenas pelo essencial: inicialização de hardware (GDT/TSS/IDT, APIC/IOAPIC/SMP, PIT, PS/2), gerência de memória física (PMM) e virtual (VMM PML4 com `W^X` estrito e `NXE`), escalonamento preemptivo SMP, IPC síncrono com transferência de capacidades, memória compartilhada (SHM zero-copy), tabela de capacidades por processo (CSpace), carregador ELF64 e drivers mínimos de barramento/DMA (PCI, VirtIO-Blk, AHCI SATA, VirtIO-Net, Intel e1000).
- **Ring 3 (Servidores e Aplicativos — `user/*.rts` empacotados no `initrd.tar`):** toda a política de alto nível roda isolada em modo usuário com privilégios estritamente delegados:
  - `rts-sh.elf`: shell interativo, editor de texto e gerenciador de sessão.
  - `fsd.elf`: servidor de sistema de arquivos persistente **RTSFS v3** (diretórios, arquivos, flush).
  - `netd.elf`: pilha de rede completa (**Ethernet, ARP, IPv4, ICMP, UDP, DHCPv4, DNS, TCP/HTTP, `wget`**).
  - `rts-wm.elf`: compositor gráfico multi-janela (`1024x768` / `1280x800`), cursor PS/2, drag, Z-order, taskbar e File Manager GUI.
- **Invariantes de Engenharia:**
  - **W^X Estrito:** nenhuma página ou segmento `PT_LOAD` é simultaneamente gravável e executável.
  - **Zero instruções XMM/SSE (`0 XMM`):** código compilado com `-mno-sse`/`-mno-mmx` e `CR4.OSFXSR=0`, garantindo troca de contexto determinística sem corrupção de estado FPU.
  - **PMM Zero-Leak (`leaked=0`):** páginas privadas de processos Ring 3 são devolvidas ao PMM no encerramento, enquanto páginas externas (SHM e Framebuffer) marcadas com `PTE_OS_FOREIGN` (bit 9) nunca são liberadas indevidamente.

---

## 2. Guia Didático das Anotações RustTS no Kernel

O compilador RustTS (`rtsc`) utiliza anotações explícitas (`@...`) para impor contratos de ABI, layout de memória, segurança por capacidades e geração de código bare-metal:

| Anotação | Onde é usada | O que faz (explicação didática) |
| :--- | :--- | :--- |
| **`@sealed_sig`** | Todas as funções (`fn` / `pub fn`) | **Sela a assinatura da função na ABI do compilador.** Obriga que todas as capacidades (`cap`) usadas pela função sejam declaradas explicitamente nos parâmetros (impedindo autoridade implícita/global) e congela o contrato binário de chamada. |
| **`@component`** | Estruturas de estado (ex.: `ProcSlot`, `AhciState`, `E1000State`) | **Declara uma estrutura ECS/SoA (*Structure of Arrays*).** Permite alocação determinística em colunas tipadas (`MutColumn<T>`) dentro da `StaticArena` (sem alocador de heap `malloc`/`free`), com alinhamento de cache/64B por coluna. |
| **`@repr_c`** | `BootInfo`, `MemMapEntry` | **Garante layout de memória compatível com a ABI C.** Impede o compilador de reordenar campos da struct, essencial para interoperabilidade binária direta com o bootloader UEFI Limine. |
| **`@interrupt_handler`** | ISRs e tratadores de exceção (`#BP`, `#DE`, `#DF`, `#GP`, `#PF`, IRQ0/1/7/12/15) | **Gera prólogo e epílogo de interrupção x86_64.** Salva e restaura automaticamente registradores voláteis e encerra a função com `iretq` em vez de `ret`, preservando o contexto interrompido sem corrupção. |
| **`@kernel_entry`** | `kernel_main` | **Marca o ponto de entrada principal do kernel.** Instrui o compilador a conectar a função ao stub `_start` que inicializa o ambiente bare-metal após o handoff do bootloader Limine. |
| **`@link_section(".text.boot")`** | `kernel_main` | **Controla o posicionamento no ELF64.** Coloca o código de inicialização na seção `.text.boot`, no início do segmento executável (`r-x`) mapeado no higher-half (`0xFFFFFFFF80001000`). |
| **`@panic_handler`** | `rts_panic_handler` | **Registra o tratador global de pânico bare-metal.** Intercepta falhas irrecuperáveis em tempo de execução, imprime o código via UART COM1, sinaliza `isa-debug-exit` e paralisa a CPU com `cli; hlt`. |

### Capacidades (`cap`) utilizadas
- `cap StaticArena`: arena estática de memória para alocar colunas `@component` (`alloc_column`).
- `cap CpuControl`: controle de CPU (`cli`, `sti`, `hlt`, `barrier`, MSRs, `SYSCALL`, troca de pilhas/frames).
- `cap PageTableRoot`: controle de MMU/PML4 (`switch_root_phys`, `invlpg`, leitura/escrita física via HHDM).
- `cap InterruptTable`: registro de vetores na IDT64.
- `cap PortIO<BASE>`: acesso isolado a portas de E/S x86 a partir de `BASE` (ex.: `0x3F8` COM1, `0xCF8` PCI, `0x60` PS/2).
- `cap MmioRegion<VA>`: acesso volátil tipado a uma janela MMIO mapeada no endereço virtual `VA` (ex.: LAPIC, IOAPIC, AHCI, Intel e1000, SHM).
- `cap Framebuffer`: acesso seguro ao framebuffer gráfico GOP.
- `cap UserSyscall`: interface Ring 3 para invocar syscalls (`sys.call`, `sys.write`, `sys.exit`).

---

## 3. Mapa Completo de Pastas e Arquivos em `rts-core/`

### 3.1 Raiz e Configuração
| Arquivo | Função |
| :--- | :--- |
| [rts.toml](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/rts.toml) | Manifesto do projeto RustTS (`rts-core`). |
| [.gitignore](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/.gitignore) | Ignora artefatos de build (`build/`, logs e imagens geradas). |

### 3.2 Arquitetura e Linker (`arch/x86_64/`)
| Arquivo | Função |
| :--- | :--- |
| [limine.conf](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/arch/x86_64/limine.conf) | Configuração do bootloader Limine v8 (carrega `rts-core.elf` e módulo `initrd.tar`). |
| [linker.ld](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/arch/x86_64/linker.ld) | Script de linkagem do kernel higher-half (`0xFFFFFFFF80000000`) com separação `W^X` (`.limine_requests`, `.text.boot`/`.text`, `.rodata`, `.data`/`.bss`). |
| [user_linker.ld](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/arch/x86_64/user_linker.ld) | Script de linkagem para todos os binários Ring 3 (`0x00400000`, segmentos `W^X`). |

### 3.3 Documentação (`docs/`)
| Arquivo | Função |
| :--- | :--- |
| [KERNEL_DOCUMENTATION.md](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/docs/KERNEL_DOCUMENTATION.md) | Este relatório completo de arquitetura, módulos, anotações e limpeza. |
| [ABI_SYSCALLS.md](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/docs/ABI_SYSCALLS.md) | Especificação congelada da ABI de syscalls (`1..42`, `60`), CSpace, mapa virtual Ring 3 e opcodes IPC. |
| [RTS_OS_ARCHITECTURE_AND_GUIDE.md](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/docs/RTS_OS_ARCHITECTURE_AND_GUIDE.md) | Guia operacional e visão arquitetural do sistema `rts-os`. |

### 3.4 Kernel (`kernel/`)

#### `kernel/abi/` — Contrato Binário
- [constants.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/abi/constants.rts): fonte única de verdade para todos os números de syscall (`SYS_*`), tipos de capacidade (`CAP_*`), máscaras de direitos (`RIGHT_*`), delegações (`GRANT_*`), códigos de erro (`ABI_ERR_*`, `CAP_EACCES`), endereços virtuais Ring 3 e flags de página (`PTE_OS_FOREIGN`).

#### `kernel/arch/` — Hardware da Plataforma x86_64
- [apic_smp.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/arch/apic_smp.rts): inicialização do Local APIC (`0xFFFFFFFF90010000`) e IOAPIC (`0xFFFFFFFF90020000`), calibração determinística do LAPIC Timer (~100 Hz com janela limpa de 50 ms contra o PIT), boot SMP do núcleo AP #1 (SIPI), spinlocks de kernel e IPIs (`lapic_send_ipi_wake`, `lapic_send_ipi_tlb_shootdown`).
- [pic.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/arch/pic.rts): remapeamento e mascaramento total do PIC 8259 legado (`0x20`/`0xA0`) para evitar conflito com o APIC, leitura de ISR para detecção de IRQs espúrias (IRQ7/IRQ15) e envio de EOI.
- [pit.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/arch/pit.rts): programação do temporizador PIT 8254 Canal 0 a 100 Hz (usado como referência de calibração do LAPIC Timer).
- [ps2_kbd.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/arch/ps2_kbd.rts): driver de teclado PS/2 (Scan Code Set 1) com suporte dinâmico a layouts **US ANSI** e **PT-PT ISO 105** (incluindo `AltGr`, tecla `<`/`>` `0x56`, Ctrl e setas `0xE0`), com ring buffer SPSC de 1024 bytes.
- [ps2_mouse.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/arch/ps2_mouse.rts): driver de mouse PS/2 (canal auxiliar i8042, IRQ12), decodificação de pacotes de 3 bytes, clamping de coordenadas no framebuffer e dreno seguro do controlador i8042.

#### `kernel/boot/` — Inicialização, Memória Física e Console
- [kernel_main.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/boot/kernel_main.rts): ponto de entrada `@kernel_entry` do microkernel. Orquestra todos os estágios de boot (UART, framebuffer, GDT/TSS/IDT, PMM, VMM, LAPIC/IOAPIC/SMP, PIT/Timer, PS/2, self-tests Ring 0/Ring 3/SMP/zero-leak, sondagem PCI de disco AHCI/VirtIO-Blk e rede VirtIO-Net/Intel e1000) e lança a sessão Ring 3 (`rts-sh.elf` + `rts-wm.elf`). Também abriga os 10 `@interrupt_handler` e o `@panic_handler`.
- [fb_console.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/boot/fb_console.rts): console de texto bitmap 8×8 direto no framebuffer GOP com scroll e barra de banner (usado antes do `rts-wm` assumir posse exclusiva do GOP).
- [pmm.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/boot/pmm.rts): *Physical Memory Manager* por bitmap de frames de 4 KiB (`pmm_init`, `pmm_alloc_frame`, `pmm_free_frame`) e alocador de blocos físicos contíguos para DMA (`pmm_alloc_contiguous`).
- [shell.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/boot/shell.rts): mini-shell de diagnóstico em Ring 0 executado durante o self-test de boot (`help`, `mem`, `ticks`, `tasks`, `ls`, `cat`, etc.).

#### `kernel/drivers/` — Barramento PCI, Armazenamento e Rede
- [pci.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/drivers/pci.rts): enumerador PCI Configuration Space (`0xCF8`/`0xCFC`), busca por Vendor/Device ID (`pci_find_device`) e por Classe/Subclasse/ProgIF (`pci_find_class`), acesso a BARs de I/O e diagnóstico detalhado de dispositivos/BARs no barramento 0.
- [ahci.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/drivers/ahci.rts): driver nativo SATA **AHCI** (`class=0x01, subclass=0x06, prog_if=0x01`), mapeamento MMIO não-cacheável (`BAR5` em `0xFFFFFFFF90030000`), seleção segura da **Porta SATA 1+** (nunca escreve na Porta 0 de boot), leitura/escrita DMA (`READ/WRITE DMA EXT`) e `FLUSH CACHE EXT`.
- [virtio_blk.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/drivers/virtio_blk.rts): driver legado VirtIO-Blk PCI (`0x1AF4:0x1001`) com virtqueue DMA física e leitura/escrita síncrona de setores de 512 bytes.
- [virtio_net.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/drivers/virtio_net.rts): driver legado/transicional VirtIO-Net PCI (`0x1AF4:0x1000`), alocação física contígua dinâmica para virtqueues até `qsz=2048` (QEMU `256`, VirtualBox `1024`), leitura de MAC, TX/RX L2 zero-leak com contadores de pacotes/bytes.
- [e1000.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/drivers/e1000.rts): driver nativo **Intel PRO/1000** (`0x8086:0x100E`, `0x100F`, `0x10D3`), mapeamento MMIO (`BAR0` em `0xFFFFFFFF90040000`), leitura de MAC via EEPROM (`EERD`) com fallback `RAL0`/`RAH0`, anéis DMA de 32 descritores RX e 16 descritores TX.

#### `kernel/mm/` — Memória Virtual e Compartilhada
- [vmm.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/mm/vmm.rts): gerenciador de paginação x86_64 de 4 níveis (PML4/PDPT/PD/PT), ativação de `IA32_EFER.NXE`, políticas `W^X` e MMIO (`PCD|PWT`), clonagem de espaço de endereçamento para processos Ring 3 (`vmm_clone_kernel_pml4`), validação de ponteiros de usuário e liberação completa sem vazamentos (`vmm_free_user_pml4`, respeitando `PTE_OS_FOREIGN`).
- [shm.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/mm/shm.rts): pool de regiões de memória compartilhada (`ShmRegion`, até 8 regiões × 64 KiB) mapeadas em Ring 3 com `PTE_OS_FOREIGN` para transferência zero-copy entre `rts-sh`, `fsd`, `netd` e `rts-wm`.

#### `kernel/fs/`, `kernel/ipc/`, `kernel/sched/`, `kernel/sec/`, `kernel/syscall/`, `kernel/user/`, `kernel/tests/`
- [ramfs.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/fs/ramfs.rts): parser POSIX USTAR somente-leitura para o módulo `initrd.tar` entregue pelo Limine.
- [ipc.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/ipc/ipc.rts): 16 canais IPC em anel com envio/recebimento de payloads de 64 bits e transferência autenticada de capacidades (`ipc_send_cap` / `ipc_pop_msg_cap`).
- [sched.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/sched/sched.rts): escalonador cooperativo de tarefas Ring 0 com pilhas protegidas por página guarda (usado no self-test de troca de contexto).
- [proc.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/sched/proc.rts): tabela de processos Ring 3 (`ProcSlot`, até 8 slots), estados (`RUNNABLE`, `BLOCKED_WAIT`, `BLOCKED_READ`, `BLOCKED_IPC`, `ZOMBIE`) e escalonador preemptivo round-robin acionado pelo LAPIC Timer.
- [cspace.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/sec/cspace.rts): tabela de capacidades por processo (24 slots/processo), verificação de tipo/direitos (`cspace_check`), delegação controlada no `spawn` (`cspace_apply_grants`) e atenuação de direitos na transferência por IPC (`cspace_transfer_attenuated`).
- [dispatch.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/syscall/dispatch.rts): despachante central de todas as syscalls (`SYS_WRITE`..`SYS_EXIT`), validação de CSpace, abstração unificada de disco (AHCI/VirtIO-Blk) e rede (VirtIO-Net/Intel e1000), `SYS_MMAP` com cota e proteção de limites, `SYS_SPAWN`/`SYS_SPAWN_SHM`, `SYS_YIELD` com detecção de ociosidade (`hlt`) e limpeza no `SYS_EXIT`.
- [elf_loader.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/user/elf_loader.rts): carregador de executáveis ELF64 (`PT_LOAD`) em PML4 isolado com `W^X` estrito, pilha de 8 KiB e página guarda não-mapeada em `0x007FE000`.
- [fb_delegate.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/user/fb_delegate.rts): delegação exclusiva do framebuffer GOP (até 16 MiB / 4096 páginas) para o `rts-wm.elf` e empacotamento atômico do estado do mouse PS/2.
- [selftest.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/kernel/tests/selftest.rts): suíte de autotestes no boot validando PMM, VMM (`NXE`/`W^X`), Ring 3 `SYSCALL`, ELF64 loader, preempção Ring 3, execução paralela SMP em Core 0 + Core 1 com IPI TLB shootdown e verificação `PMM leaked=0`.

---

### 3.5 Servidores e Aplicativos Ring 3 (`user/`)

| Arquivo | Papel no `rts-os` |
| :--- | :--- |
| [rts_sh.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/user/rts_sh/rts_sh.rts) | Shell interativo Ring 3 com parser tokenizado (match exato do comando + `Usage:` para argumentos faltantes + zero falhas silenciosas + tratamento de `CAP_EACCES`), editor interativo (`edit` com `Ctrl+S`/`Ctrl+Q` e verificação de salvamento) e roteamento de saída para o Terminal GUI do `rts-wm`. |
| [fsd.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/user/fsd/fsd.rts) | Servidor de sistema de arquivos persistente **RTSFS v3** (64 entradas, diretórios hierárquicos com `parent_id`, migração segura v2 → v3, flush automático para AHCI/VirtIO-Blk, propagação de erros `CAP_EACCES` e `FS_ERR_*`, exposição da tabela via SHM0 para `rts-sh` e `rts-wm`). |
| [netd.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/user/netd/netd.rts) | Servidor de rede TCP/IP completo em Ring 3: Ethernet L2, ARP, IPv4, ICMP Echo (4× ping rico), UDP (incluindo download confiável com ACK + CRC32), cliente **DHCPv4** real (`DISCOVER/OFFER/REQUEST/ACK` + fallback estático), cliente **DNS** (com erros explícitos `NXDOMAIN`/timeout), cliente **TCP/HTTP** (`httpget`) e **`wget`** (download direto para SHM0 + gravação em disco). |
| [rts_wm.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/user/rts_wm/rts_wm.rts) | Compositor gráfico multi-janela em Ring 3: janelas Terminal (`64×36` com scroll), System Monitor (CPUs, NIC `VirtIO`/`e1000`, disco AHCI/VirtIO-Blk, ticks, mouse) e File Manager GUI (navegação de diretórios RTSFS v3 e preview de arquivos), com Z-order, drag de janela, botões `[X]`/`[_]`, taskbar inferior e cursor PS/2. |
| [hello.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/user/hello/hello.rts) | Binário ELF64 mínimo para validar carregamento Ring 3 e `exec` do disco (exit `77`). |
| [proc_a.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/user/proc_a/proc_a.rts) / [proc_b.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/user/proc_b/proc_b.rts) | Processos paralelos para validação de isolamento de memória virtual e execução simultânea SMP em Core 0 (`exit=11`) e Core 1 (`exit=22`). |
| [ipc_worker.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/user/ipc_worker/ipc_worker.rts) | Sonda de segurança CSpace: tenta 6 operações não autorizadas (confirmando 6 negações `CAP_EACCES`) e envia `0xC0DE0042` via IPC autorizado. |
| [fault_test.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/user/fault_test/fault_test.rts) | Provoca `#PF` proposital em endereço não-mapeado (`0x00990000`) para provar que o microkernel mata o processo (`exit=139`) mantendo o shell e o sistema intactos. |
| [netapp.rts](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/user/netapp/netapp.rts) | Aplicativo ELF64 baixado pela rede via UDP confiável (`netget`), gravado no RTSFS e executado em Ring 3 (`exit=88`). |
| [readme.txt](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/user/initrd_files/readme.txt) | Arquivo de texto empacotado no `initrd.tar` para validação do RAMFS USTAR. |

### 3.6 Build, Automação e Terceiros
- [build_and_verify.ps1](file:///c:/Users/luizc/Documents/ROOTSZERA/Projetos/RustTS/rts-core/scripts/build_and_verify.ps1): pipeline completo que compila os 10 binários Ring 3, empacota `initrd.tar`, compila e linka `rts-core.elf`, audita `W^X` e `0 XMM`, gera os discos UEFI VirtualBox (`rts-os-vbox.vhd` e `rts-data-vbox.vhd`) e executa 4 boots automatizados no QEMU (VirtIO-Net Boot #1 + Persistência Boot #2 + Intel e1000 Boot #4 + VHD UEFI Boot #3).
- `third_party/limine/`: binários e cabeçalhos oficiais do bootloader Limine v8 (`BOOTX64.EFI`, etc.).

---

## 4. Resumo da Auditoria e Limpeza de Redundâncias

Durante a revisão integral de `rts-core/`, foram identificados e removidos os seguintes códigos mortos/redundantes sem alterar nenhuma funcionalidade ou contrato de ABI:

1. **Módulo legado `kernel/net/net.rts` (301 linhas) removido:** pilha de rede protótipo em Ring 0 que havia sido integralmente substituída pelo servidor Ring 3 `user/netd/netd.rts`. Removidos também os imports `import net.net;`, a alocação morta `net_state` em `kernel_main.rts`, a chamada `net_init(net_state)` e o parâmetro não utilizado `net_state` em `dispatch.rts`.
2. **`kernel/arch/apic_smp.rts`:** removidas 2 funções wrapper não utilizadas (`lapic_read_u32`, `lapic_write_u32`).
3. **`kernel/arch/pic.rts`:** removidas 3 funções legadas de unmask do PIC 8259 não utilizadas após a migração para IOAPIC (`pic_unmask_irq0`, `pic_unmask_irq0_irq1`, `pic_unmask_irq0_irq1_irq12`).
4. **`kernel/mm/vmm.rts`:** removida a função não utilizada `vmm_copy_phys_to_user`.
5. **`kernel/user/elf_loader.rts`:** removidas 2 funções não utilizadas (`elf_alloc_and_map_page` e sua auxiliar privada `elf_find_mapped_phys`).
6. **`kernel/boot/kernel_main.rts`:** removida a chamada duplicada de `diskinfo\n` na sequência de smoke test do Boot #1.
7. **Padronização didática:** 100% dos 36 arquivos `.rts` ativos (kernel e Ring 3) receberam comentários didáticos em português (`//`) explicando cada módulo, cada função e cada anotação (`@sealed_sig`, `@component`, `@repr_c`, `@interrupt_handler`, `@kernel_entry`, `@link_section`, `@panic_handler`).

---

## 5. Guia Prático de Comandos do Terminal (`rts-sh`) e Funcionalidades

Todos os comandos abaixo funcionam tanto no **Terminal GUI** dentro do desktop (`rts-wm.elf`) quanto na serial `COM1`. Chamadas sem argumentos obrigatórios exibem `Usage: <sintaxe>` e comandos desconhecidos exibem `[rts-sh] unknown cmd: <nome> (type 'help')`.

### 5.1 Sistema de Arquivos Persistente (`RTSFS v3` via `fsd.elf`)

| Comando | O que faz | Exemplo |
| :--- | :--- | :--- |
| `diskinfo` | Mostra driver ativo (`AHCI SATA Port 1` ou `VirtIO-Blk PCI`), capacidade, status `RTSFS v3`, entradas usadas (`N/64`), espaço livre e contadores `read`/`write`/`flush`. | `diskinfo` |
| `pwd` | Imprime o diretório de trabalho atual. | `pwd` |
| `cd [dir]` | Navega para um diretório absoluto, relativo, `.` ou `..` (sem argumento volta à raiz `/`). Reporta `Error: not a directory` se apontar para um arquivo. | `cd /docs` / `cd ..` / `cd` |
| `mkdir <dir>` | Cria um diretório persistente no `RTSFS v3` com flush imediato. | `mkdir /docs` / `mkdir /bin` |
| `rmdir <dir>` | Remove um diretório vazio (recusa se houver arquivos/subdiretórios dentro). | `rmdir /tmp` |
| `ls [dir]` | Lista arquivos e `<DIR>` do diretório atual (ou do caminho informado). | `ls` / `ls /docs` |
| `write <arq> <texto>` | Cria ou sobrescreve um arquivo de texto no disco e faz flush imediato. | `write /docs/nota.txt Ola rts-os` |
| `cat <arq>` | Exibe o conteúdo de um arquivo do `RTSFS v3` (com fallback para `initrd.tar`). | `cat /docs/nota.txt` |
| `cp <orig> <dest>` | Copia arquivos entre diretórios do disco ou extrai binários do RAMFS (`/initrd/<nome>`). | `cp /initrd/hello.elf /bin/hello.elf` |
| `edit <arq>` | Abre o editor de texto interativo em tela cheia no Terminal GUI (cria arquivo novo se não existir; bloqueia diretórios). Atalhos: **setas** navegam, **`Ctrl+S`** salva com flush (`[SAVED]`), **`Ctrl+Q`** ou **`ESC`** sai. | `edit /docs/nota.txt` |
| `exec <elf>` | Carrega e executa um binário ELF64 diretamente do disco persistente (ou do `initrd.tar` como fallback) em Ring 3 isolado e exibe o código de saída. | `exec /bin/hello.elf` |
| `rm <arq>` | Remove um arquivo do `RTSFS v3` e sincroniza metadados. | `rm /docs/nota.txt` |
| `sync` | Força `SYS_BLK_FLUSH` (`FLUSH CACHE EXT` no AHCI) para garantir persistência física. | `sync` |
| `fsformat` | Formata o disco de dados com um `RTSFS v3` limpo (64 entradas). | `fsformat` |

### 5.2 Rede TCP/IP em Ring 3 (`netd.elf` — VirtIO-Net & Intel e1000)

| Comando | O que faz | Exemplo |
| :--- | :--- | :--- |
| `dhcp` | Executa handshake **DHCPv4** real (`DISCOVER -> OFFER -> REQUEST -> ACK`) na porta UDP `68 -> 67`, exibindo IPv4, máscara, gateway e DNS (com fallback estático `10.0.2.15/24` se não houver servidor DHCP). | `dhcp` |
| `netinfo` | Exibe driver de rede detectado (`Intel e1000` ou `VirtIO-Net Legacy`), endereço MAC real, IPv4 (`DHCP` ou `Static Fallback`), gateway, DNS e contadores TX/RX. | `netinfo` |
| `netping [ip]` | Resolve gateway via ARP, faz 4 pings ICMP Echo (com RTT em ms e estatísticas de perda) e testa conectividade HTTP (`TCP :80`). Sem IP, testa o gateway (`10.0.2.2`). | `netping` / `netping 1.1.1.1` |
| `dns <host>` | Consulta registro `A` via UDP `:53` e exibe IP resolvido e tempo, ou erro explícito (`NXDOMAIN` / timeout). | `dns example.com` / `dns nonexistent.invalid` |
| `httpget <host> [path]` | Resolve DNS, abre conexão TCP `:80`, envia `GET` HTTP/1.0 e imprime status + corpo no Terminal GUI. | `httpget example.com /` |
| `wget <host> <path> <arq>` | Baixa o conteúdo HTTP (removendo cabeçalhos) e grava diretamente no `RTSFS v3` via SHM0 + `fsd` com flush. | `wget example.com / /docs/index.html` |

### 5.3 Terminal, Teclado e Desktop Multi-Janela (`rts-wm.elf`)

| Comando / Recurso | O que faz | Exemplo |
| :--- | :--- | :--- |
| `clear` / `cls` | Limpa o buffer do Terminal GUI e reposiciona o cursor no topo. | `clear` |
| `keymap [pt\|us]` | Consulta ou alterna em tempo real o layout do teclado PS/2 entre **PT-PT ISO 105** (padrão, com `AltGr`, `<`/`>` e `Shift+7 = /`) e **US ANSI**. | `keymap` / `keymap pt` / `keymap us` |
| `wmstart` | Inicia (ou confirma se já ativo) o compositor gráfico `rts-wm.elf` com 3 janelas. | `wmstart` |
| **Janelas & Mouse PS/2** | Clique em qualquer janela para trazê-la ao topo (**Z-order**); arraste pela barra de título (**drag**); use **`[_]`** para minimizar, **`[X]`** para fechar e a **taskbar inferior** (`[Terminal]`, `[Monitor]`, `[Files]`) para reabrir/alternar. | Clique em `[Files]` na taskbar |
| **File Manager GUI (`[Files]`)** | Lista diretórios e arquivos do `RTSFS v3` via `fsd`: clique em um `<DIR>` para entrar, **`[Up]`** para subir, **`[Refresh]`** para atualizar, clique em um arquivo para ver **preview** de texto e em **`[Run]`** para executar binários `.elf`. | Clique em `bin` -> `hello.elf` -> `[Run]` |
| **System Monitor (`[Monitor]`)** | Atualiza em tempo real (10 Hz): CPUs SMP (`2 Cores`), NIC ativa (`e1000` ou `VirtIO`), disco (`AHCI P1` ou `VirtIO-Blk`), uptime em ticks/segundos e posição/botões do mouse. | Visível ao lado do Terminal |

### 5.4 Sistema, Memória e Segurança por Capacidades (CSpace)

| Comando | O que faz | Exemplo |
| :--- | :--- | :--- |
| `help` | Exibe o resumo rápido de todos os comandos disponíveis. | `help` |
| `caps` | Lista os 16 handles de capacidade (`0..15`) ativos na CSpace do `rts-sh`. | `caps` |
| `mmaptest` | Valida as proteções do `SYS_MMAP`: rejeita colisão na pilha (`0x00800000`), higher-half (`0xFFFFFFFF80000000`) e overflow não-canônico, e aloca 8 KiB R/W em `0x01000000`. | `mmaptest` |
| `capxfer` | Cria canal IPC e SHM dinâmicos via `CAP_FACTORY`, valida rejeição de payload > 48 bits e transfere a capacidade entre handles via `SYS_IPC_SEND_CAP`/`RECV_CAP`. | `capxfer` |
| `faulttest` | Lança `fault_test.elf` que provoca `#PF` proposital em `0x00990000`; prova que o kernel encerra apenas o processo faltoso (`exit=139`) mantendo o shell vivo. | `faulttest` |
| `ipc` | Lança `ipc_worker.elf`, que sofre 6 negações `CAP_EACCES` ao tentar operações não autorizadas e entrega `0xC0DE0042` no canal autorizado. | `ipc` |
| `exit` | Encerra ordenadamente `rts-wm`, `netd`, `fsd` e o shell `rts-sh`. | `exit` |

### 5.5 Exemplo de Sessão Completa (VirtualBox / QEMU)

```text
rts-sh> diskinfo
rts-sh> mkdir /docs
rts-sh> mkdir /bin
rts-sh> cp /initrd/hello.elf /bin/hello.elf
rts-sh> exec /bin/hello.elf
rts-sh> dhcp
rts-sh> netinfo
rts-sh> netping
rts-sh> wget example.com / /docs/index.html
rts-sh> cat /docs/index.html
rts-sh> edit /docs/notas.txt
```
*(No editor: digite o texto, pressione `Ctrl+S` para gravar em disco e `Ctrl+Q` para voltar ao shell; clique em `[Files]` na barra inferior para navegar em `/docs` e `/bin` pela interface gráfica.)*
