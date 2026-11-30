# VoxChannel

Canal direto de comandos por voz e perguntas no Windows 11, minimizado na bandeja do sistema com **Push-to-talk** (`Left Alt + G` por padrão) e overlay otimizado para jogos **180+ Hz**.

## Recursos

- **Push-to-talk global em microssegundos** (`WH_KEYBOARD_LL` em thread dedicada, distinguindo `Left Alt` de `Right Alt/AltGr` e suprimindo a tecla `G` sem vazar ao jogo).
- **STT e comandos 100% locais e offline**:
  - Abrir aplicativos do catálogo ou do Menu Iniciar e sites cadastrados.
  - Controle de volume mestre (WASAPI/CoreAudio) e mídia.
  - Controle de janelas, ditado Unicode (`SendInput`) e atalhos na janela ativa.
  - Scripts pré-cadastrados por apelido em `config.json`.
  - Confirmação de 8 s para ações destrutivas (`desligar`, `reiniciar`, `suspender`, `fechar [app]`).
- **Fallback Gemini Interactions API (`v1`)**: responde perguntas e interpreta pedidos livres (`store: false`, chave cifrada com Windows DPAPI).
- **Overlay MPO-friendly + Modo Competitivo**:
  - Janela estática (0 FPS), opaca, sem blur e oculta (`SW_HIDE`) em repouso (= 0% GPU/DWM).
  - *Fallback* automático só em áudio em *Exclusive Fullscreen* e **Modo Competitivo** na bandeja para suprimir visual em jogos 180+ Hz.
- **Gestão de RAM**: `whisper-server.exe` roda em CPU controlada (4 threads, `BELOW_NORMAL`) e é encerrado após inatividade (`idle_unload_secs`), mantendo o app em ~5–10 MB na bandeja.

## Como Configurar e Executar

1. Baixe o runtime `whisper.cpp` (`v1.8.4`) e o modelo quantizado em pt-BR:
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\scripts\setup-whisper.ps1 -Model base
   ```
   *(Opcional: `-Model small` para maior precisão.)*

2. Compile em modo release:
   ```powershell
   cargo build --release
   ```

3. Execute `.\target\release\vox-channel.exe` (ou passe `--dry-run-power` para testar comandos de energia/fechamento sem desligar o PC).

4. Clique com o botão direito no ícone do **VoxChannel** na bandeja do Windows:
   - Abra **Configurações...** para ajustar atalho, microfone, modelo Whisper/Gemini, TTS, Modo Competitivo e salvar sua **Chave da API Gemini** (protegida por DPAPI; também aceita variável `GEMINI_API_KEY`).
   - Use **Abrir config.json** para cadastrar seus aplicativos, sites, atalhos e scripts personalizados.
