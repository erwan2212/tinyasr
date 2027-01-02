@echo off
rem transcribe.bat - transcribe an audio file with tinyasr-cli (English)
rem usage: transcribe.bat <audio> [out.txt]
rem run from D:\tinyasr\tinyasr (this folder); the transcript is written here

setlocal
set CLI=cli\target\release\tinyasr-cli.exe
set MODEL=models\en-es-it-pt.tzf.gz

if "%~1"=="" (
    echo usage: %~nx0 ^<audio^> [out.txt]
    exit /b 1
)
if not exist "%CLI%" (
    echo %CLI% not found - build it first: cd cli ^&^& cargo build --release
    exit /b 1
)

set OUT=%~2
if "%OUT%"=="" set OUT=%~n1.txt

"%CLI%" -m %MODEL% -l en -o %OUT% "%~1"
if errorlevel 1 (
    echo transcription failed
    exit /b 1
)
echo transcript written to %OUT%
endlocal