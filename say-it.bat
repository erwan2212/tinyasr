@echo off
rem say-it.bat - speak an Italian sentence with say.py (TTS)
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

chcp 65001 >nul
set "SENT=La volpe bianca non cambia mai le sue macchie, e il buio non può coprire per lungo tempo la verità."

rem run say.py from the parent folder so its default --model path resolves
(echo %SENT%) | (cd .. && python "tinyasr\%SAY%" --lang it)
endlocal