/*
 * PROJECT:     sudo
 * LICENSE:     GPL-3.0-or-later (https://spdx.org/licenses/GPL-3.0-or-later)
 * PURPOSE:     Run a command with administrator rights
 */

#include <windows.h>
#include "sudoargs.h"
#include <libernt/seclelev.h>
#include "resource.h"

#include <stdarg.h>
#include <stdlib.h>
#include <wchar.h>

static HANDLE PasswordInput = NULL;
static DWORD PasswordMode = 0;

static void WriteText(HANDLE Output, const WCHAR *Text, DWORD Length)
{
    DWORD Mode;
    DWORD Written;

    if (GetConsoleMode(Output, &Mode))
    {
        WriteConsoleW(Output, Text, Length, &Written, NULL);
    }
    else
    {
        UINT CodePage = GetConsoleOutputCP();
        int ByteLength = WideCharToMultiByte(CodePage, 0, Text, Length,
                                             NULL, 0, NULL, NULL);
        CHAR *Buffer;

        if (ByteLength == 0)
        {
            return;
        }
        Buffer = HeapAlloc(GetProcessHeap(), 0, ByteLength);
        if (Buffer == NULL)
        {
            return;
        }
        if (WideCharToMultiByte(CodePage, 0, Text, Length,
                                Buffer, ByteLength, NULL, NULL) != 0)
        {
            WriteFile(Output, Buffer, ByteLength, &Written, NULL);
        }
        HeapFree(GetProcessHeap(), 0, Buffer);
    }
}

static void PrintResource(HANDLE Output, UINT MessageId, ...)
{
    WCHAR Format[1024];
    WCHAR *Message = NULL;
    va_list Arguments;
    DWORD Length;

    if (!LoadStringW(GetModuleHandleW(NULL), MessageId, Format,
                     sizeof(Format) / sizeof(Format[0])))
    {
        return;
    }

    va_start(Arguments, MessageId);
    Length = FormatMessageW(FORMAT_MESSAGE_FROM_STRING |
                            FORMAT_MESSAGE_ALLOCATE_BUFFER,
                            Format, 0, 0, (LPWSTR)&Message, 0, &Arguments);
    va_end(Arguments);

    if (Length != 0)
    {
        WriteText(Output, Message, Length);
        LocalFree(Message);
    }
}

static BOOL GetElevation(BOOL *Elevated)
{
    HANDLE Token;
    TOKEN_ELEVATION Elevation;
    DWORD ReturnLength;
    BOOL Result = FALSE;

    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &Token))
    {
        return FALSE;
    }

    if (GetTokenInformation(Token, TokenElevation, &Elevation,
                            sizeof(Elevation), &ReturnLength))
    {
        *Elevated = Elevation.TokenIsElevated != 0;
        Result = TRUE;
    }

    CloseHandle(Token);
    return Result;
}

static const WCHAR *SkipArgument(const WCHAR *Text)
{
    if (*Text == L'"')
    {
        ++Text;
        while (*Text != L'\0' && *Text != L'"')
        {
            ++Text;
        }
        if (*Text == L'"')
        {
            ++Text;
        }
    }
    else
    {
        while (*Text != L'\0' && *Text != L' ' && *Text != L'\t')
        {
            ++Text;
        }
    }
    return Text;
}

static const WCHAR *NextArgument(const WCHAR *Text)
{
    Text = SkipArgument(Text);
    while (*Text == L' ' || *Text == L'\t')
    {
        ++Text;
    }
    return Text;
}

static HANDLE OpenConsoleDevice(const WCHAR *Name, BOOL Inherit)
{
    SECURITY_ATTRIBUTES Attributes;

    Attributes.nLength = sizeof(Attributes);
    Attributes.lpSecurityDescriptor = NULL;
    Attributes.bInheritHandle = Inherit;

    return CreateFileW(Name, GENERIC_READ | GENERIC_WRITE,
                       FILE_SHARE_READ | FILE_SHARE_WRITE,
                       Inherit ? &Attributes : NULL,
                       OPEN_EXISTING, 0, NULL);
}

static BOOL OpenChildHandles(DWORD ProcessId, const DWORD Numbers[3],
                             HANDLE Handles[3])
{
    HANDLE Parent = NULL;
    DWORD Index;

    Handles[0] = NULL;
    Handles[1] = NULL;
    Handles[2] = NULL;

    if (Numbers[0] != 0 || Numbers[1] != 0 || Numbers[2] != 0)
    {
        Parent = OpenProcess(PROCESS_DUP_HANDLE, FALSE, ProcessId);
        if (Parent == NULL)
        {
            return FALSE;
        }
    }

    for (Index = 0; Index < 3; ++Index)
    {
        if (Numbers[Index] == 0)
        {
            const WCHAR *Name = Index == 0 ? L"CONIN$" : L"CONOUT$";

            Handles[Index] = OpenConsoleDevice(Name, TRUE);
            if (Handles[Index] == INVALID_HANDLE_VALUE)
            {
                Handles[Index] = NULL;
                goto Fail;
            }
        }
        else if (!DuplicateHandle(Parent, ULongToHandle(Numbers[Index]),
                                  GetCurrentProcess(), &Handles[Index], 0,
                                  TRUE, DUPLICATE_SAME_ACCESS))
        {
            goto Fail;
        }
    }

    if (Parent != NULL)
    {
        CloseHandle(Parent);
    }
    return TRUE;

Fail:
    if (Parent != NULL)
    {
        CloseHandle(Parent);
    }
    for (Index = 0; Index < 3; ++Index)
    {
        if (Handles[Index] != NULL &&
            Handles[Index] != INVALID_HANDLE_VALUE)
        {
            CloseHandle(Handles[Index]);
        }
    }
    return FALSE;
}

static BOOL WINAPI IgnoreControl(DWORD ControlType)
{
    return TRUE;
}

static BOOL WINAPI RestorePasswordMode(DWORD ControlType)
{
    if (PasswordInput != NULL)
    {
        SetConsoleMode(PasswordInput, PasswordMode);
    }
    return FALSE;
}

static DWORD RunCommand(const WCHAR *Command)
{
    SIZE_T Length = (wcslen(Command) + 1) * sizeof(WCHAR);
    WCHAR *Copy = HeapAlloc(GetProcessHeap(), 0, Length);
    STARTUPINFOW StartupInfo;
    PROCESS_INFORMATION ProcessInfo;
    DWORD ExitCode = 1;

    if (Copy == NULL)
    {
        return 1;
    }
    CopyMemory(Copy, Command, Length);

    ZeroMemory(&StartupInfo, sizeof(StartupInfo));
    ZeroMemory(&ProcessInfo, sizeof(ProcessInfo));
    StartupInfo.cb = sizeof(StartupInfo);

    if (!CreateProcessW(NULL, Copy, NULL, NULL, TRUE, 0, NULL, NULL,
                        &StartupInfo, &ProcessInfo))
    {
        DWORD Error = GetLastError();
        HeapFree(GetProcessHeap(), 0, Copy);
        PrintResource(GetStdHandle(STD_ERROR_HANDLE), IDS_CANNOT_RUN,
                      Command, Error);
        return 1;
    }

    HeapFree(GetProcessHeap(), 0, Copy);
    if (WaitForSingleObject(ProcessInfo.hProcess, INFINITE) != WAIT_OBJECT_0 ||
        !GetExitCodeProcess(ProcessInfo.hProcess, &ExitCode))
    {
        ExitCode = 1;
    }

    CloseHandle(ProcessInfo.hThread);
    CloseHandle(ProcessInfo.hProcess);
    return ExitCode;
}

static WCHAR *QuoteString(const WCHAR *Text)
{
    SIZE_T Length = wcslen(Text);
    WCHAR *Result = HeapAlloc(GetProcessHeap(), 0,
                              (Length + 3) * sizeof(WCHAR));

    if (Result == NULL)
    {
        return NULL;
    }
    Result[0] = L'"';
    CopyMemory(Result + 1, Text, Length * sizeof(WCHAR));
    Result[Length + 1] = L'"';
    Result[Length + 2] = L'\0';
    return Result;
}

/* ComSpec is not used: any program of the user may have changed it */
static WCHAR *GetShellCommand(void)
{
    static const WCHAR Shell[] = L"\\cmd.exe";
    WCHAR Path[MAX_PATH];
    UINT Length = GetSystemDirectoryW(Path, MAX_PATH);

    if (Length == 0 || Length + sizeof(Shell) / sizeof(Shell[0]) > MAX_PATH)
    {
        return NULL;
    }
    CopyMemory(Path + Length, Shell, sizeof(Shell));
    return QuoteString(Path);
}

static DWORD GetRedirectedHandle(DWORD StdHandle)
{
    HANDLE Handle = GetStdHandle(StdHandle);
    DWORD Mode;

    if (Handle == NULL || Handle == INVALID_HANDLE_VALUE ||
        GetConsoleMode(Handle, &Mode))
    {
        return 0;
    }
    return HandleToULong(Handle);
}

static SIZE_T FormatNumber(DWORD Value, WCHAR *Buffer)
{
    WCHAR Reverse[10];
    SIZE_T Count = 0;
    SIZE_T Index;

    do
    {
        Reverse[Count++] = (WCHAR)(L'0' + Value % 10);
        Value /= 10;
    }
    while (Value != 0);

    for (Index = 0; Index < Count; ++Index)
    {
        Buffer[Index] = Reverse[Count - Index - 1];
    }
    Buffer[Count] = L'\0';
    return Count;
}

static WCHAR *BuildChildCommandLine(const WCHAR *ModulePath,
                                    const WCHAR *Command)
{
    WCHAR Numbers[4][11];
    SIZE_T Lengths[4];
    SIZE_T ModuleLength = wcslen(ModulePath);
    SIZE_T CommandLength = wcslen(Command);
    SIZE_T Characters = ModuleLength + CommandLength + 16;
    SIZE_T Index;
    WCHAR *Result;
    WCHAR *Position;

    Lengths[0] = FormatNumber(GetCurrentProcessId(), Numbers[0]);
    Lengths[1] = FormatNumber(GetRedirectedHandle(STD_INPUT_HANDLE),
                              Numbers[1]);
    Lengths[2] = FormatNumber(GetRedirectedHandle(STD_OUTPUT_HANDLE),
                              Numbers[2]);
    Lengths[3] = FormatNumber(GetRedirectedHandle(STD_ERROR_HANDLE),
                              Numbers[3]);
    for (Index = 0; Index < 4; ++Index)
    {
        Characters += Lengths[Index];
    }

    Result = HeapAlloc(GetProcessHeap(), 0, Characters * sizeof(WCHAR));
    if (Result == NULL)
    {
        return NULL;
    }
    Position = Result;

    *Position++ = L'"';
    CopyMemory(Position, ModulePath, ModuleLength * sizeof(WCHAR));
    Position += ModuleLength;
    *Position++ = L'"';
    *Position++ = L' ';
    CopyMemory(Position, L"--child", 7 * sizeof(WCHAR));
    Position += 7;
    *Position++ = L' ';
    for (Index = 0; Index < 4; ++Index)
    {
        CopyMemory(Position, Numbers[Index], Lengths[Index] * sizeof(WCHAR));
        Position += Lengths[Index];
        *Position++ = L' ';
    }
    CopyMemory(Position, Command, CommandLength * sizeof(WCHAR));
    Position += CommandLength;
    *Position = L'\0';
    return Result;
}

static DWORD RunLoggedOn(const WCHAR *ModulePath, WCHAR *CommandLine,
                         const WCHAR *CurrentDirectory)
{
    HANDLE Input = OpenConsoleDevice(L"CONIN$", FALSE);
    HANDLE Output;
    DWORD Mode;
    DWORD Attempt;
    DWORD Result = 1;
    WCHAR Password[256];

    if (Input == INVALID_HANDLE_VALUE)
    {
        return 1;
    }
    Output = OpenConsoleDevice(L"CONOUT$", FALSE);
    if (Output == INVALID_HANDLE_VALUE)
    {
        CloseHandle(Input);
        return 1;
    }
    if (!GetConsoleMode(Input, &Mode))
    {
        CloseHandle(Output);
        CloseHandle(Input);
        return 1;
    }

    PasswordInput = Input;
    PasswordMode = Mode;
    if (!SetConsoleCtrlHandler(RestorePasswordMode, TRUE))
    {
        PasswordInput = NULL;
        CloseHandle(Output);
        CloseHandle(Input);
        return 1;
    }

    for (Attempt = 0; Attempt < 3; ++Attempt)
    {
        DWORD Count = 0;
        STARTUPINFOW StartupInfo;
        PROCESS_INFORMATION ProcessInfo;
        BOOL Created;
        DWORD Error;
        DWORD ExitCode = 1;

        ZeroMemory(Password, sizeof(Password));
        PrintResource(Output, IDS_PASSWORD);
        if (!SetConsoleMode(Input, Mode & ~ENABLE_ECHO_INPUT))
        {
            goto Done;
        }

        if (!ReadConsoleW(Input, Password, 255, &Count, NULL))
        {
            SetConsoleMode(Input, Mode);
            WriteText(Output, L"\r\n", 2);
            SecureZeroMemory(Password, sizeof(Password));
            goto Done;
        }
        while (Count > 0 &&
               (Password[Count - 1] == L'\r' || Password[Count - 1] == L'\n'))
        {
            --Count;
        }
        Password[Count] = L'\0';

        SetConsoleMode(Input, Mode);
        WriteText(Output, L"\r\n", 2);
        ZeroMemory(&StartupInfo, sizeof(StartupInfo));
        ZeroMemory(&ProcessInfo, sizeof(ProcessInfo));
        StartupInfo.cb = sizeof(StartupInfo);

        Created = CreateProcessWithLogonW(L"", NULL, Password,
                                          SECL_LOGON_ELEVATE, ModulePath,
                                          CommandLine, CREATE_NO_WINDOW, NULL,
                                          CurrentDirectory, &StartupInfo,
                                          &ProcessInfo);
        SecureZeroMemory(Password, sizeof(Password));
        Error = GetLastError();

        if (!Created)
        {
            if (Error == ERROR_LOGON_FAILURE)
            {
                PrintResource(Output, IDS_WRONG_PASSWORD);
                if (Attempt < 2)
                {
                    continue;
                }
            }
            else if (Error == ERROR_ACCOUNT_RESTRICTION)
            {
                PrintResource(Output, IDS_NO_PASSWORD);
            }
            else if (Error == ERROR_ACCESS_DENIED)
            {
                PrintResource(Output, IDS_NOT_ADMIN);
            }
            else
            {
                PrintResource(Output, IDS_FAILED, Error);
            }
            goto Done;
        }

        SetConsoleCtrlHandler(RestorePasswordMode, FALSE);
        PasswordInput = NULL;
        SetConsoleCtrlHandler(IgnoreControl, TRUE);
        if (WaitForSingleObject(ProcessInfo.hProcess, INFINITE) != WAIT_OBJECT_0 ||
            !GetExitCodeProcess(ProcessInfo.hProcess, &ExitCode))
        {
            ExitCode = 1;
        }
        CloseHandle(ProcessInfo.hThread);
        CloseHandle(ProcessInfo.hProcess);
        Result = ExitCode;
        goto Done;
    }

Done:
    SetConsoleCtrlHandler(RestorePasswordMode, FALSE);
    PasswordInput = NULL;
    CloseHandle(Output);
    CloseHandle(Input);
    return Result;
}

int wmain(int argc, wchar_t *argv[])
{
    BOOL Elevated;
    SUDO_MODE Mode;
    const WCHAR *Command = NULL;
    WCHAR *AllocatedCommand = NULL;
    WCHAR *CommandLine = NULL;
    WCHAR ModulePath[MAX_PATH];
    WCHAR CurrentDirectory[MAX_PATH];
    DWORD ExitCode;
    DWORD Length;

    if (!GetElevation(&Elevated))
    {
        return 1;
    }

    if (Elevated && argc >= 7 && wcscmp(argv[1], L"--child") == 0)
    {
        DWORD ProcessId = wcstoul(argv[2], NULL, 10);
        DWORD Numbers[3];
        const WCHAR *RawCommand = GetCommandLineW();
        HANDLE Handles[3];

        Numbers[0] = wcstoul(argv[3], NULL, 10);
        Numbers[1] = wcstoul(argv[4], NULL, 10);
        Numbers[2] = wcstoul(argv[5], NULL, 10);

        RawCommand = NextArgument(RawCommand);
        RawCommand = NextArgument(RawCommand);
        RawCommand = NextArgument(RawCommand);
        RawCommand = NextArgument(RawCommand);
        RawCommand = NextArgument(RawCommand);
        RawCommand = NextArgument(RawCommand);
        Command = RawCommand;

        FreeConsole();
        if (!AttachConsole(ProcessId))
        {
            return 1;
        }

        if (!OpenChildHandles(ProcessId, Numbers, Handles))
        {
            return 1;
        }
        if (!SetStdHandle(STD_INPUT_HANDLE, Handles[0]) ||
            !SetStdHandle(STD_OUTPUT_HANDLE, Handles[1]) ||
            !SetStdHandle(STD_ERROR_HANDLE, Handles[2]))
        {
            CloseHandle(Handles[2]);
            CloseHandle(Handles[1]);
            CloseHandle(Handles[0]);
            return 1;
        }

        SetConsoleCtrlHandler(NULL, FALSE);
        if (!SetConsoleCtrlHandler(IgnoreControl, TRUE))
        {
            CloseHandle(Handles[2]);
            CloseHandle(Handles[1]);
            CloseHandle(Handles[0]);
            return 1;
        }

        ExitCode = RunCommand(Command);
        CloseHandle(Handles[2]);
        CloseHandle(Handles[1]);
        CloseHandle(Handles[0]);
        return ExitCode;
    }

    Mode = SudoParse(GetCommandLineW(), &Command);
    if (Mode == SUDO_USAGE)
    {
        PrintResource(GetStdHandle(STD_OUTPUT_HANDLE), IDS_USAGE);
        return 0;
    }

    if (Mode == SUDO_SHELL)
    {
        AllocatedCommand = GetShellCommand();
        if (AllocatedCommand == NULL)
        {
            return 1;
        }
        Command = AllocatedCommand;
    }

    if (Elevated)
    {
        ExitCode = RunCommand(Command);
        if (AllocatedCommand != NULL)
        {
            HeapFree(GetProcessHeap(), 0, AllocatedCommand);
        }
        return ExitCode;
    }

    Length = GetModuleFileNameW(NULL, ModulePath, MAX_PATH);
    if (Length == 0 || Length >= MAX_PATH)
    {
        if (AllocatedCommand != NULL)
        {
            HeapFree(GetProcessHeap(), 0, AllocatedCommand);
        }
        return 1;
    }
    Length = GetCurrentDirectoryW(MAX_PATH, CurrentDirectory);
    if (Length == 0 || Length >= MAX_PATH)
    {
        if (AllocatedCommand != NULL)
        {
            HeapFree(GetProcessHeap(), 0, AllocatedCommand);
        }
        return 1;
    }

    CommandLine = BuildChildCommandLine(ModulePath, Command);
    if (CommandLine == NULL)
    {
        if (AllocatedCommand != NULL)
        {
            HeapFree(GetProcessHeap(), 0, AllocatedCommand);
        }
        return 1;
    }

    ExitCode = RunLoggedOn(ModulePath, CommandLine, CurrentDirectory);
    HeapFree(GetProcessHeap(), 0, CommandLine);
    if (AllocatedCommand != NULL)
    {
        HeapFree(GetProcessHeap(), 0, AllocatedCommand);
    }
    return ExitCode;
}

