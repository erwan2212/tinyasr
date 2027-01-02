@echo off
rem say-en.bat - speak an English sentence with say.py (TTS)
rem run from D:\tinyasr\tinyasr (this folder)

setlocal
set SAY=say.py
set TTSMODEL=..\sherpa-onnx-supertonic-3-tts-int8-2026-05-11

if not exist "%SAY%" (
    echo %SAY% not found
    exit /b 1
)
if not exist "%TTSMODEL%" (
    echo TTS model not found: %TTSMODEL%
    echo unpack it from the parent folder: tar xf sherpa-onnx-supertonic-3-tts-int8-2026-05-11.tar.bz2
    exit /b 1
)

set "SENT=The quick brown fox jumps over the lazy dog, while the sun sets slowly over the quiet little village."

rem run say.py from the parent folder so its default --model path resolves
(echo %SENT%) | (cd .. && python "tinyasr\%SAY%" --lang en)
endlocal