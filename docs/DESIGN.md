# VoxChannel — Design de Arquitetura

- **Status**: Validado (Design Lock)
- **Data**: 2026-11-27
- **Plataforma Alvo**: Windows 11 Pro x64 (AMD Ryzen 5 5600 12 threads, 16 GB RAM, AMD Radeon RX 9060 XT, monitor 180 Hz)
- **Stack Tecnológica**: Rust nativo (`windows-rs`, Win32/WASAPI puro) + `whisper-server.exe` (`whisper.cpp` pré-compilado) sob demanda + Gemini Interactions API `v1`

---

## 1. Resumo do Entendimento (Understanding Summary)

- **O que será construído**: Um aplicativo desktop nativo para Windows 11 minimizado na bandeja do sistema (*system tray*), oferecendo um canal direto de comandos por voz ativado via **Push-to-talk** por atalho global configurável (padrão `Left Alt + G`).
- **Propósito**: Permitir controle direto e instantâneo do PC — abrir aplicativos e sites, controlar volume, mídia e janelas, ditar texto e disparar atalhos na janela ativa, executar scripts pré-cadastrados — além de responder perguntas em linguagem natural sem interromper o fluxo de trabalho ou jogo.
- **Público-alvo**: Uso pessoal em estação única Windows 11, incluindo execução sobre jogos em tela cheia a 180+ FPS sem introduzir *input lag* ou quedas perceptíveis de *frametime*.
- **Processamento Híbrido**: Captura de áudio, transcrição de voz (STT) e roteamento/execução de comandos diretos ocorrem **100% localmente e offline**. A nuvem (Gemini API) é consultada apenas como *fallback* para responder perguntas abertas ou interpretar intenções ambíguas.
- **Feedback Não Intrusivo**: Overlay flutuante discreto otimizado para jogos 180+ Hz que **não rouba o foco**, acompanhado de beeps sutis de início/fim de escuta, texto copiável e leitura por voz (TTS) offline opcional/ativável.
- **Explicit Non-Goals (Fora de Escopo)**:
  - Escuta contínua em segundo plano por *wake word* (o microfone só abre enquanto o atalho está pressionado).
  - Geração e execução arbitrária de comandos PowerShell/terminal pela IA.
  - Automação visual baseada em visão computacional ou cliques simulados de mouse em coordenadas arbitrárias.
  - Injeção de DLLs ou *hooking* gráfico (DXGI/Vulkan/OpenGL) dentro de processos de jogos (segurança total contra falsos positivos de anti-cheat).
  - Suporte multiusuário, contas remotas ou sincronização de histórico em nuvem.

---

## 2. Premissas e Requisitos Não Funcionais (NFRs)

| Categoria | Especificação / Premissa |
|---|---|
| **Idioma** | Português do Brasil (pt-BR) como idioma principal de fala e interface, com tolerância a nomes de aplicativos e termos técnicos em inglês. |
| **Desempenho e Latência** | • Callback do atalho global em microssegundos (~1–5 µs) sem GC.<br>• Comandos locais executados em até **~1,5 s** após soltar o atalho.<br>• Perguntas ao Gemini respondidas em **~1,5–4 s** (dependente da rede/API).<br>• **Consumo em repouso na bandeja**: ~5–10 MB RAM, ~0% CPU e **0% GPU/DWM** (`SW_HIDE`).<br>• Impacto nulo em jogos 180+ Hz em repouso e mínimo/nulo durante a exibição do overlay. |
| **Escala** | Uso individual local; histórico recente opcional armazenado apenas localmente na máquina. |
| **Privacidade e Segurança** | • Áudio capturado exclusivamente durante o pressionamento do atalho e descartado da memória após a transcrição local (áudio bruto nunca é enviado à nuvem).<br>• Apenas texto transcrito de perguntas ou comandos ambíguos é enviado ao Gemini com `store: false`.<br>• Chave da API Gemini protegida com **Windows DPAPI** (`CryptProtectData`), nunca em texto plano no disco.<br>• Catálogo fechado de ações e confirmação em 2 passos (8 s) para ações destrutivas. |
| **Confiabilidade e Limites do OS** | • **Modo Offline**: todos os comandos locais permanecem 100% funcionais sem internet ou sem chave de API.<br>• Inicialização automática com o Windows configurável na bandeja.<br>• **Limitação de UIPI/UAC**: se a janela em foco rodar elevada (como Administrador) e o VoxChannel não estiver elevado, o Windows bloqueará a injeção de ditado/atalhos (`SendInput`); o app deve detectar e orientar o usuário claramente. |
| **Manutenção** | Projeto modular em Rust (`e:\projetos\vox-channel`), com catálogo de apps, sites, atalhos e scripts editável em `config.json` e/ou pela janela de configurações. |

---

## 3. Decision Log Completo

| # | Decisão | Alternativas Consideradas | Justificativa |
|---|---|---|---|
| **D1** | Controle direto do PC + ditado/atalhos + perguntas via IA | Só comandos locais; só agente IA; só ditado | Combina automação imediata de desktop com utilidade prática para dúvidas rápidas. |
| **D2** | Push-to-talk (`Left Alt + G` padrão, configurável) | Toque único com VAD; liga/desliga manual | Mais rápido, previsível e evita ativações acidentais durante chamadas ou jogos. |
| **D3** | Processamento híbrido (STT + comandos locais; Gemini só em fallback) | Tudo em nuvem; LLM local (Ollama); só busca web | Baixa latência e funcionamento offline para comandos, sem exigir LLM pesado local competindo com jogos. |
| **D4** | Overlay discreto sem foco + beeps + TTS opcional | Só texto; só áudio; apenas Toast do Windows | Feedback imediato, copiável e flexível sem tirar o usuário da aplicação ou jogo em foco. |
| **D5** | Catálogo seguro + confirmação em ações destrutivas + ditado/atalhos | Sem confirmação; PowerShell arbitrário por IA; escopo mínimo | Equilibra autonomia útil no dia a dia com proteção contra erros de transcrição vocal. |
| **D6** | Rust nativo (`windows-rs`, Win32 puro) + `whisper.cpp` pré-compilado sob demanda + Gemini REST | C++20 nativo; C# / .NET 8; Host C# + Worker Python | <10 MB em idle, zero pausas de GC no hook de teclado, segurança de memória/concorrência 24/7 e toolchain `rustc` já disponível no ambiente sem depender de CMake/Build Tools de C++. |
| **D7** | Overlay estático MPO-friendly (`0 FPS`, `SW_HIDE` em idle, janela única opaca sem blur) + Modo Competitivo (só áudio em jogos) | Overlay animado 60 FPS / Acrylic; injeção no jogo | Preserva *Independent Flip* / MPO a 180+ Hz na RX 9060 XT, evita queda de FPS/VRR e elimina qualquer risco com anti-cheat. |
| **D8** | Gemini Interactions API `v1` (`POST /v1/interactions`, `store: false`, `gemini-4-hydrogen` / `gemini-3.5-flash-lite`, *function calling* restrito) | `generateContent` legado; armazenar histórico no servidor | API atual recomendada, baixa latência, privacidade (`store: false`) e saída estruturada segura. |
| **D9** | Windows DPAPI para API key + janela de confirmação de 8 s para ações destrutivas | Chave em texto plano no JSON; confirmação permanente | Protege credenciais vinculadas ao usuário do Windows e impede desligamentos/fechamentos acidentais. |

---

## 4. Design Final

### 4.1 Arquitetura Geral, Threads e Gestão de RAM

O aplicativo será compilado como um **executável único Windows GUI em Rust** (`#![windows_subsystem = "windows"]`, sem janela de console), garantindo **instância única** na inicialização por meio de `CreateMutexW`.

Para eliminar *input lag* no teclado e evitar qualquer impacto em *frametime* de jogos, as responsabilidades são isoladas em **4 threads dedicadas** comunicando-se via canais *lock-free* / mensagens Win32:

```mermaid
flowchart LR
    T1["Thread 1: Hook WH_KEYBOARD_LL (microssegundos, lock-free)"] -->|"PttStart / PttStop"| T4["Thread 4: Worker Orquestrador (BELOW_NORMAL, 4 threads STT)"]
    T1 -->|"PostMessage estado UI"| T2["Thread 2: UI Win32 (Tray, Overlay, Settings)"]
    T4 -->|"Inicia / Para captura"| T3["Thread 3: Áudio WASAPI (16 kHz mono sob demanda)"]
    T3 -->|"Buffer PCM 16 kHz"| T4
    T4 -->|"Texto / Resposta / Confirmação"| T2
    T4 -->|"Fallback texto (HTTPS)"| G["Gemini Interactions API v1"]
    G -->|"function_call / model_output"| T4
```

- **Thread 1 — Hook de Teclado (`WH_KEYBOARD_LL`)**: Executa exclusivamente seu próprio *message loop* Win32 para que nenhum processamento de UI, áudio ou rede atrase a resposta do hook. O callback executa em ~1–5 µs sem alocações nem I/O, distinguindo `VK_LMENU` (Left Alt) de `VK_RMENU` (AltGr) e suprimindo o evento da tecla principal (`G` ou configurada) enquanto o combo estiver ativo para não vazar comandos ao jogo.
- **Thread 2 — UI Win32**: Gerencia o ícone na bandeja (`Shell_NotifyIconW`), o overlay flutuante e a janela de configurações. Em repouso, o overlay permanece oculto (`SW_HIDE`) e a janela de configurações não existe em memória.
- **Thread 3 — Áudio WASAPI**: Abre o microfone configurado apenas quando recebe `PttStart`, grava amostras PCM 16 kHz mono em buffer pré-alocado na RAM e fecha/libera o dispositivo de captura imediatamente ao receber `PttStop`.
- **Thread 4 — Worker de Orquestração & STT**: Roda com prioridade `BELOW_NORMAL` e gerencia o processo filho `whisper-server.exe` (`CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS`, associado a um **Windows Job Object** `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) limitado a **4 das 12 threads** do Ryzen 5 5600, sem uso da GPU RX 9060 XT (evitando FFI bruto com structs C variáveis entre versões).

**Gestão de RAM (*Idle Unload*)**:
- Em repouso na bandeja, o consumo permanece em **~5–10 MB**.
- No momento em que o usuário pressiona `Left Alt + G` e começa a falar, o worker inicia em paralelo o `whisper-server.exe` carregando o modelo Whisper quantizado (ex.: `ggml-base-q5_1.bin` ou `ggml-small-q5_1.bin`) do SSD para a RAM (~150–400 ms, oculto pelo tempo da fala).
- Após um período de inatividade configurável (padrão **180 segundos**), o worker encerra o processo filho, devolvendo 100% da memória do modelo (~100–350 MB) ao sistema operacional sem fragmentação de heap.

---

### 4.2 Fluxo de Dados, Roteamento Local e Integração Gemini

#### Passo a Passo da Execução

1. **Captura Push-to-talk**:
   - **Pressionar `Left Alt + G`**: toca beep curto de entrada, atualiza overlay para *"Ouvindo..."* (respeitando o modo de jogo) e inicia captura WASAPI + pré-carregamento paralelo do Whisper.
   - **Soltar o atalho**: fecha microfone, toca beep de encerramento e descarta capturas menores que **250 ms** (toques acidentais).
   - **Transcrição local**: o `whisper.cpp` transcreve o buffer PCM para texto em `pt-BR`.

2. **Camada 1 — Roteador Local Determinístico (< 5 ms, 100% offline)**:
   - Normaliza a string (minúsculas, remoção de acentos e pontuação supérflua).
   - Faz correspondência por regras determinísticas e *fuzzy matching* controlado sobre o catálogo de `config.json` e índice local de atalhos `.lnk` do Menu Iniciar:
     - **Apps e Sites**: *"abrir [nome]"* (ex.: navegador, Discord, Steam, URLs cadastradas).
     - **Volume e Mídia**: *"volume 40"*, *"aumentar/baixar volume"*, *"mutar"*, *"pausar"*, *"próxima música"* via CoreAudio/WASAPI e teclas virtuais de mídia.
     - **Janelas e Energia**: *"minimizar/maximizar janela"*, *"fechar [app]"*, *"desligar"*, *"reiniciar"*, *"suspender"* (ações de fechamento/energia acionam o gate de confirmação).
     - **Ditado e Atalhos**: *"digitar [texto]"* (via `SendInput` com `KEYEVENTF_UNICODE` na janela em foco) e *"atalho [nome]"* (combos cadastrados).
     - **Scripts Pré-cadastrados**: executa exclusivamente por ID/apelido mapeado no `config.json`.

3. **Camada 2 — Fallback Gemini Interactions API (`v1`)**:
   - Acionada **somente** se a Camada 1 não encontrar correspondência confiável (perguntas gerais ou pedidos formulados de maneira livre).
   - Envia apenas o texto transcrito via `POST https://generativelanguage.googleapis.com/v1/interactions` com cabeçalhos `x-goog-api-key` (descriptografada em memória via DPAPI) e `Content-Type: application/json`:
     - `model`: `gemini-4-hydrogen` (ou `gemini-3.5-flash-lite`, configurável).
     - `store`: `false`.
     - `system_instruction`: instrui respostas concisas em pt-BR adequadas para leitura rápida em overlay/voz e uso de ferramentas apenas quando o usuário pedir ação no PC.
     - `tools`: declarações `type: "function"` limitadas às ações seguras do catálogo (nunca shell arbitrário).
   - **Tratamento da resposta (`steps`)**:
     - Se houver passo `function_call`: o executor local valida os argumentos contra o catálogo fechado e aplica confirmação se a ação for destrutiva.
     - Se houver passo `model_output`: exibe o texto no card copiável do overlay e, se o **TTS** estiver ligado, sintetiza localmente via Windows Speech offline (`SAPI` / `Windows.Media.SpeechSynthesis`).

#### Esquema Enxuto de `config.json`

```json
{
  "hotkey": { "modifiers": ["LAlt"], "key": "G" },
  "audio": { "input_device_id": null, "max_record_secs": 30, "min_record_ms": 250 },
  "whisper": { "model": "base-q5_1", "threads": 4, "idle_unload_secs": 180 },
  "gemini": { "model": "gemini-4-hydrogen", "timeout_ms": 8000 },
  "feedback": {
    "beeps_enabled": true,
    "tts_enabled": false,
    "competitive_audio_only_in_games": false
  },
  "apps": {
    "discord": "C:\\Users\\...\\Discord.exe",
    "navegador": "msedge.exe"
  },
  "sites": {
    "youtube": "https://www.youtube.com"
  },
  "shortcuts": {
    "copiar": ["Ctrl", "C"],
    "mutar mic": ["Ctrl", "Shift", "M"]
  },
  "scripts": {
    "otimizar rede": "E:\\projetos\\executar-otimizar-rede.bat"
  }
}
```

---

### 4.3 Overlay Otimizado para Jogos Fullscreen (180+ Hz), Bandeja e Configurações

#### Estratégia para 180+ FPS / Monitor 180 Hz (RX 9060 XT)

No Windows 11, o DWM opera na taxa nativa do monitor (180 Hz) e GPUs RDNA com suporte a **MPO (*Multi-Plane Overlay*)** podem compor uma janela flutuante em plano de hardware separado mantendo o jogo em *Independent Flip* (sem perda de FreeSync/VRR e sem aumento de *input lag*). Para preservar essas condições ao máximo:

1. **Zero FPS em repouso e em exibição**: o overlay **não possui loop de animação a 60 FPS**. Ele permanece oculto (`SW_HIDE` = 0% GPU/DWM) e, quando visível, é **totalmente estático** — repinta apenas 1 frame a cada transição de estado (*Ouvindo* → *Processando* → *Resultado*).
2. **Janela única "MPO-friendly"**: `WS_POPUP` com `WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`, desenhada em GDI/Direct2D com fundo opaco e bordas simples — **sem *blur*, sem *Acrylic/Mica* e sem janelas filhas**.
3. **Não rouba foco nem cliques durante escuta**: durante *"Ouvindo..."* e *"Processando..."*, recebe `WS_EX_TRANSPARENT` (*click-through*), garantindo que cliques do mouse dentro do jogo nunca sejam interceptados.
4. **Card de resposta interativo sob demanda**: em respostas de perguntas, exibe botão **Copiar** e auto-oculta após temporizador (ex.: 4 s para confirmações de comando, 12 s para respostas, pausando a contagem enquanto o cursor estiver sobre o card).
5. **Detecção de Fullscreen (`SHQueryUserNotificationState`) e Modo Competitivo**:
   - Em *Exclusive Fullscreen* legado (`QUNS_RUNNING_D3D_FULL_SCREEN`), o app faz *fallback* automático para **modo só áudio (beeps + TTS)** sem forçar janela sobre o contexto exclusivo (evita piscadas ou *Alt-Tab* acidental).
   - **Modo Competitivo (toggle rápido na bandeja)**: quando ativado, suprime o overlay visual em **qualquer** jogo em tela cheia (inclusive *Borderless / Flip Model* a 180+ Hz), operando 100% por beeps + TTS para garantir **0% absoluto** de interferência em *frametime*, MPO e *input lag* mesmo quando outros overlays (Discord/Steam/Afterburner) já estiverem ocupando planos da GPU.

#### Bandeja do Sistema e Configurações

- **Menu da Bandeja (`Shell_NotifyIconW`)**:
  - Alternar **TTS (Leitura por voz)**
  - Alternar **Modo Competitivo (só áudio em jogos)**
  - Abrir **Configurações**
  - Visualizar **Última resposta / Copiar última resposta**
  - Abrir **`config.json`** no editor padrão e **Recarregar catálogo**
  - Alternar **Iniciar com o Windows** (registro `HKCU\...\Run`)
  - **Sair**
- **Janela de Configurações (Win32 nativa sob demanda)**:
  - Criada apenas quando aberta e destruída (`DestroyWindow`) ao fechar para manter a pegada em repouso abaixo de 10 MB.
  - Permite capturar visualmente o atalho Push-to-talk (padrão `Left Alt + G`), selecionar microfone, escolher modelo Whisper + tempo de *idle unload*, salvar/atualizar a chave da API Gemini (criptografada imediatamente via DPAPI) e escolher o modelo Gemini.

---

### 4.4 Segurança, Tratamento de Erros, Casos de Borda e Riscos

#### Confirmação e Credenciais

- **Ações Destrutivas (`desligar`, `reiniciar`, `suspender`, `fechar [app]`)**: nunca executam no primeiro comando. O app exibe o pedido de confirmação no overlay (e lê via TTS, se ativo) abrindo uma janela de **8 segundos**: o usuário pode segurar o atalho e dizer *"confirmar"* / *"sim"* ou clicar em **Confirmar** no card; qualquer outra fala ou expiração do tempo cancela com segurança.
- **Armazenamento de Segredos**: a chave Gemini é cifrada com `CryptProtectData` (DPAPI, escopo de usuário atual) e salva em arquivo binário dedicado (`secrets.bin`), jamais em `config.json`.

#### Casos de Borda e Resiliência

| Cenário | Comportamento Esperado |
|---|---|
| **Sem internet / HTTP 429 / Chave ausente** | Comandos locais funcionam normalmente; perguntas exibem mensagem curta de indisponibilidade no overlay sem travar a bandeja. |
| **Janela em foco elevada (Admin/UAC)** | UIPI bloqueia `SendInput` (ditado/atalhos); o executor detecta falha/privilégio diferente e avisa no overlay que a ação exige iniciar o VoxChannel como Administrador. |
| **Tecla presa / bloqueio de tela** | Limite rígido de gravação de **30 s**; `WM_WTSSESSION_CHANGE` (Win+L / troca de sessão) limpa imediatamente estado de teclas modificadoras e aborta gravação pendente. |
| **Microfone desconectado / alterado** | Captura trata `AUDCLNT_E_DEVICE_INVALIDATED`, libera stream com segurança, notifica erro breve e reabre o dispositivo padrão/configurado no próximo Push-to-talk. |
| **Duplo acionamento rápido** | Enquanto uma transcrição está finalizando, novo `PttStart` ou ignora com beep discreto ou enfileira após liberação limpa do microfone, sem *data race*. |

#### Riscos Conhecidos e Mitigações

- **Saturação de planos MPO por outros overlays**: se Discord, Steam ou RTSS já estiverem ativos no jogo, o overlay visual pode forçar *Composed Flip* durante os segundos em que aparece. *Mitigação*: janela estática opaca oculta em idle + **Modo Competitivo** na bandeja.
- **Cold-load do modelo Whisper no primeiro uso após *idle unload***: carregar ~150–250 MB do disco pode levar ~200–400 ms. *Mitigação*: iniciar o carregamento em paralelo assim que o usuário pressiona o atalho (antes de ele terminar a frase).
- **Compatibilidade de versão do binário `whisper.cpp`**: fixar versão (`v1.8.4`) no script de setup (`scripts/setup-whisper.ps1`), associar o processo filho a um Job Object para evitar processos órfãos e exibir erro claro caso `whisper-server.exe` ou o modelo `.bin` esteja ausente.

---

### 4.5 Estratégia de Testes e Estrutura Modular Prevista

#### Estratégia de Testes

1. **Testes Unitários (`cargo test`)**:
   - Normalização de texto pt-BR (remoção de acentos, pontuação, números falados para volume).
   - Roteador local e *fuzzy matching* (comandos de app, site, volume, mídia, ditado, atalho, script por ID e fallback para nuvem).
   - Máquina de estados do Push-to-talk (distinção `LAlt` vs `AltGr`, descarte < 250 ms, limite 30 s, reset em perda de sessão).
   - Máquina de confirmação destrutiva (transição pendente → confirmado dentro de 8 s vs expirado/cancelado).
   - Cliente Gemini REST com servidor HTTP mock local (serialização de `store: false`, parsing de `steps` com `function_call` e `model_output`, timeouts e erros HTTP).
2. **Testes de Integração**:
   - Transcrição real com `whisper.cpp` a partir de arquivos `.wav` curtos em pt-BR (16 kHz mono).
   - Ciclo de carga e descarga de memória (*idle unload*) verificando liberação de contexto.
   - Ciclo de criptografia/descriptografia com DPAPI no Windows.
3. **Validação Manual no Windows 11**:
   - Uso contínuo na bandeja com `Left Alt + G` (confirmando que `G` não vaza para editores/jogos).
   - Modo `dry-run` para ações destrutivas (desligar/reiniciar/fechar).
   - Teste em jogo fullscreen a 180+ FPS na RX 9060 XT comparando *frametime* com overlay padrão vs Modo Competitivo.

#### Estrutura Modular Prevista (`e:\projetos\vox-channel`)

```text
vox-channel/
├── Cargo.toml
├── docs/
│   └── DESIGN.md
└── src/
    ├── main.rs          # Instância única (CreateMutexW), bootstrap de threads e ciclo de vida
    ├── config.rs        # Leitura/escrita de config.json, catálogo e índice de atalhos .lnk
    ├── secrets.rs       # Proteção e leitura da chave Gemini via Windows DPAPI
    ├── hotkey.rs        # Thread dedicada WH_KEYBOARD_LL (Left Alt + G configurável, supressão)
    ├── audio.rs         # Captura WASAPI 16 kHz mono sob demanda + beeps sutis
    ├── stt.rs           # Gerenciador whisper-server.exe (Job Object) + idle unload
    ├── router.rs        # Normalização pt-BR e roteador determinístico Camada 1
    ├── gemini.rs        # Cliente REST para Gemini Interactions API v1 (store: false)
    ├── executor.rs      # Execução segura (apps, CoreAudio, SendInput, scripts, gate 8s)
    ├── tts.rs           # Síntese de voz offline Windows Speech (opcional/ativável)
    └── ui/
        ├── mod.rs
        ├── tray.rs      # Ícone na bandeja (Shell_NotifyIconW) e menu rápido
        ├── overlay.rs   # Overlay Win32 estático MPO-friendly + detecção fullscreen
        └── settings.rs  # Janela nativa de configurações sob demanda
```
