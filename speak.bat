@echo off
rem speak.bat - transcribe an audio file with tinyasr-cli, then speak it back (TTS)
rem usage: speak.bat <audio>
rem run from D:\tinyasr\tinyasr (this folder)

setlocal
set CLI=cli\target\release\tinyasr-cli.exe
set MODEL=models\en-es-it-pt.tzf.gz
set SAY=say.py
set TTSMODEL=..\sherpa-onnx-supertonic-3-tts-int8-2026-05-11

if "%~1"=="" (
    echo usage: %~nx0 ^<audio^>
    exit /b 1
)
if not exist "%CLI%" (
    echo %CLI% not found - build it first: cd cli ^&^& cargo build --release
    exit /b 1
)
if not exist "%SAY%" (
    echo %SAY% not found
    exit /b 1
)
if not exist "%TTSMODEL%" (
    echo TTS model not found: %TTSMODEL%
    echo unpack it from the parent folder: tar xf sherpa-onnx-supertonic-3-tts-int8-2026-05-11.tar.bz2
    exit /b 1
)

rem run say.py from the parent folder so its default --model path resolves
"%CLI%" -m %MODEL% -l en "%~1" | (cd .. && python "tinyasr\%SAY%")
if errorlevel 1 (
    echo failed
    exit /b 1
)
endlocal