@echo off
rem say-fr.bat - speak a French sentence with say.py (TTS)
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
set "SENT=Le petit poulet s'est enfui de la cuisine pendant que la pluie tombait doucement sur les toits de la ville."

rem run say.py from the parent folder so its default --model path resolves
(echo %SENT%) | (cd .. && python "tinyasr\%SAY%" --lang fr)
endlocal