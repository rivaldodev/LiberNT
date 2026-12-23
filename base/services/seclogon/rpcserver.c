/*
 * PROJECT:     ReactOS Secondary Logon Service
 * LICENSE:     GPL-2.0+ (https://spdx.org/licenses/GPL-2.0+)
 * PURPOSE:     Secondary Logon service RPC server
 * COPYRIGHT:   Eric Kohl 2022 <eric.kohl@reactos.org>
 */

/* INCLUDES *****************************************************************/

#include "precomp.h"
#include <libernt/seclelev.h>

#include <seclogon_s.h>
#include <wchar.h>

WINE_DEFAULT_DEBUG_CHANNEL(seclogon);

/* Exported by advapi32, but in no public header */
BOOL
WINAPI
LogonUserExExW(
    _In_ PCWSTR lpszUsername,
    _In_opt_ PCWSTR lpszDomain,
    _In_opt_ PCWSTR lpszPassword,
    _In_ DWORD dwLogonType,
    _In_ DWORD dwLogonProvider,
    _In_opt_ PTOKEN_GROUPS pTokenGroups,
    _Out_opt_ PHANDLE phToken,
    _Out_opt_ PSID *ppLogonSid,
    _Out_opt_ PVOID *ppProfileBuffer,
    _Out_opt_ LPDWORD pdwProfileLength,
    _Out_opt_ PQUOTA_LIMITS pQuotaLimits);

/* FUNCTIONS *****************************************************************/


void __RPC_FAR * __RPC_USER midl_user_allocate(SIZE_T len)
{
    return HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, len);
}


void __RPC_USER midl_user_free(void __RPC_FAR * ptr)
{
    HeapFree(GetProcessHeap(), 0, ptr);
}


DWORD
StartRpcServer(VOID)
{
    NTSTATUS Status;

    Status = lpServiceGlobals->StartRpcServer(L"seclogon", ISeclogon_v1_0_s_ifspec);
    TRACE("StartRpcServer returned 0x%08lx\n", Status);

    return RtlNtStatusToDosError(Status);
}


DWORD
StopRpcServer(VOID)
{
    NTSTATUS Status;

    Status = lpServiceGlobals->StopRpcServer(ISeclogon_v1_0_s_ifspec);
    TRACE("StopRpcServer returned 0x%08lx\n", Status);

    return RtlNtStatusToDosError(Status);
}


#define SECL_TOKEN_ACCESS (TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | \
                           TOKEN_ADJUST_DEFAULT | TOKEN_ADJUST_SESSIONID)

/* A token handed over by the caller is used only for a caller that may impersonate (CreateProcessWithTokenW) */
static
BOOL
SeclTakeCallerToken(
    _In_ handle_t hBinding,
    _In_ SECL_REQUEST *pRequest,
    _Out_ PHANDLE phToken)
{
    PRIVILEGE_SET Privilege;
    HANDLE hClientToken = NULL;
    HANDLE hCallerProcess = NULL;
    HANDLE hCallerToken = NULL;
    OBJECT_BASIC_INFORMATION BasicInfo;
    TOKEN_TYPE Type;
    DWORD dwLength;
    NTSTATUS Status;
    BOOL bHeld = FALSE;
    BOOL bTaken = FALSE;
    DWORD dwError = ERROR_PRIVILEGE_NOT_HELD;
    BOOL bResult;

    *phToken = NULL;

    Privilege.PrivilegeCount = 1;
    Privilege.Control = PRIVILEGE_SET_ALL_NECESSARY;
    Privilege.Privilege[0].Attributes = 0;
    if (!LookupPrivilegeValueW(NULL, SE_IMPERSONATE_NAME, &Privilege.Privilege[0].Luid))
        return FALSE;

    if (RpcImpersonateClient(hBinding) != RPC_S_OK)
    {
        SetLastError(ERROR_ACCESS_DENIED);
        return FALSE;
    }

    if (OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, TRUE, &hClientToken))
    {
        if (!PrivilegeCheck(hClientToken, &Privilege, &bHeld))
            bHeld = FALSE;
        CloseHandle(hClientToken);
    }

    /* The handle is taken as the caller, so it comes only from a process the caller could take it from itself */
    if (bHeld)
    {
        hCallerProcess = OpenProcess(PROCESS_DUP_HANDLE, FALSE, pRequest->dwProcessId);
        bTaken = hCallerProcess != NULL &&
                 DuplicateHandle(hCallerProcess,
                                 (HANDLE)(ULONG_PTR)pRequest->hToken,
                                 GetCurrentProcess(),
                                 &hCallerToken,
                                 0,
                                 FALSE,
                                 DUPLICATE_SAME_ACCESS);
        dwError = GetLastError();
        if (hCallerProcess != NULL)
            CloseHandle(hCallerProcess);
    }

    RpcRevertToSelf();

    if (!bTaken)
    {
        SetLastError(dwError);
        return FALSE;
    }

    Status = NtQueryObject(hCallerToken, ObjectBasicInformation, &BasicInfo, sizeof(BasicInfo), NULL);
    if (!NT_SUCCESS(Status) ||
        (BasicInfo.GrantedAccess & SECL_TOKEN_ACCESS) != SECL_TOKEN_ACCESS ||
        !GetTokenInformation(hCallerToken, TokenType, &Type, sizeof(Type), &dwLength))
    {
        CloseHandle(hCallerToken);
        SetLastError(NT_SUCCESS(Status) ? ERROR_ACCESS_DENIED : RtlNtStatusToDosError(Status));
        return FALSE;
    }

    /* A primary token is used as it is, so one that a process already uses is refused when its session is set */
    if (Type == TokenPrimary)
    {
        *phToken = hCallerToken;
        return TRUE;
    }

    bResult = DuplicateTokenEx(hCallerToken,
                               MAXIMUM_ALLOWED,
                               NULL,
                               SecurityImpersonation,
                               TokenPrimary,
                               phToken);
    CloseHandle(hCallerToken);

    return bResult;
}


/* The caller's process is opened as the caller and its session read from its own token, never from what the request names */
static
BOOL
SeclOpenCaller(
    _In_ handle_t hBinding,
    _In_ DWORD dwProcessId,
    _In_ DWORD dwAccess,
    _Out_ PHANDLE phProcess,
    _Out_ PDWORD pdwSessionId)
{
    HANDLE hClientToken = NULL;
    DWORD dwLength;
    DWORD dwError;

    *phProcess = NULL;
    *pdwSessionId = 0;

    if (RpcImpersonateClient(hBinding) != RPC_S_OK)
    {
        SetLastError(ERROR_ACCESS_DENIED);
        return FALSE;
    }

    if (OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, TRUE, &hClientToken) &&
        GetTokenInformation(hClientToken, TokenSessionId, pdwSessionId, sizeof(*pdwSessionId), &dwLength))
    {
        *phProcess = OpenProcess(dwAccess, FALSE, dwProcessId);
    }
    dwError = GetLastError();

    if (hClientToken != NULL)
        CloseHandle(hClientToken);

    RpcRevertToSelf();

    SetLastError(dwError);
    return *phProcess != NULL;
}


/* The process of CreateProcessWithTokenW is the caller's child and inherits only the standard handles the caller passes */
static
BOOL
SeclCreateTokenProcess(
    _In_ HANDLE hToken,
    _In_ SECL_REQUEST *pRequest,
    _In_ HANDLE hCallerProcess,
    _In_ DWORD dwCreationFlags,
    _In_opt_ PVOID pEnvironment,
    _In_ LPSTARTUPINFOW pStartupInfo,
    _Out_ LPPROCESS_INFORMATION pProcessInfo)
{
    STARTUPINFOEXW StartupInfo;
    HANDLE ahInherit[3];
    ULONG cInherit = 0;
    SIZE_T cbAttributes = 0;
    DWORD dwError;
    BOOL bResult;
    ULONG i, j;

    ZeroMemory(&StartupInfo, sizeof(StartupInfo));
    StartupInfo.StartupInfo = *pStartupInfo;
    StartupInfo.StartupInfo.cb = sizeof(StartupInfo);

    if (pRequest->dwStartupFlags & STARTF_USESTDHANDLES)
    {
        StartupInfo.StartupInfo.dwFlags |= STARTF_USESTDHANDLES;
        StartupInfo.StartupInfo.hStdInput = (HANDLE)(ULONG_PTR)pRequest->hStdInput;
        StartupInfo.StartupInfo.hStdOutput = (HANDLE)(ULONG_PTR)pRequest->hStdOutput;
        StartupInfo.StartupInfo.hStdError = (HANDLE)(ULONG_PTR)pRequest->hStdError;
        ahInherit[0] = StartupInfo.StartupInfo.hStdInput;
        ahInherit[1] = StartupInfo.StartupInfo.hStdOutput;
        ahInherit[2] = StartupInfo.StartupInfo.hStdError;
        for (i = 0; i < ARRAYSIZE(ahInherit); i++)
        {
            if (ahInherit[i] == NULL || ahInherit[i] == INVALID_HANDLE_VALUE)
                continue;
            for (j = 0; j < cInherit && ahInherit[j] != ahInherit[i]; j++)
                ;
            if (j == cInherit)
                ahInherit[cInherit++] = ahInherit[i];
        }
    }
    ASSERT(cInherit <= ARRAYSIZE(ahInherit));

    InitializeProcThreadAttributeList(NULL, 2, 0, &cbAttributes);
    StartupInfo.lpAttributeList = HeapAlloc(GetProcessHeap(), 0, cbAttributes);
    if (StartupInfo.lpAttributeList == NULL)
    {
        SetLastError(ERROR_NOT_ENOUGH_MEMORY);
        return FALSE;
    }

    bResult = InitializeProcThreadAttributeList(StartupInfo.lpAttributeList, cInherit ? 2 : 1, 0, &cbAttributes);
    if (!bResult)
    {
        dwError = GetLastError();
        HeapFree(GetProcessHeap(), 0, StartupInfo.lpAttributeList);
        SetLastError(dwError);
        return FALSE;
    }

    bResult = UpdateProcThreadAttribute(StartupInfo.lpAttributeList,
                                        0,
                                        PROC_THREAD_ATTRIBUTE_PARENT_PROCESS,
                                        &hCallerProcess,
                                        sizeof(hCallerProcess),
                                        NULL,
                                        NULL) &&
              (cInherit == 0 ||
               UpdateProcThreadAttribute(StartupInfo.lpAttributeList,
                                         0,
                                         PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                                         ahInherit,
                                         cInherit * sizeof(HANDLE),
                                         NULL,
                                         NULL));
    if (bResult)
    {
        bResult = CreateProcessAsUserW(hToken,
                                       pRequest->ApplicationName,
                                       pRequest->CommandLine,
                                       NULL,
                                       NULL,
                                       cInherit != 0,
                                       dwCreationFlags | EXTENDED_STARTUPINFO_PRESENT,
                                       pEnvironment,
                                       pRequest->CurrentDirectory,
                                       &StartupInfo.StartupInfo,
                                       pProcessInfo);
    }

    dwError = GetLastError();
    DeleteProcThreadAttributeList(StartupInfo.lpAttributeList);
    HeapFree(GetProcessHeap(), 0, StartupInfo.lpAttributeList);
    SetLastError(dwError);
    return bResult;
}


/* Runs a process elevated for the caller itself: only the password is taken on trust, never a name, token or environment */
static
DWORD
SeclElevate(
    _In_ handle_t hBinding,
    _In_ SECL_REQUEST *pRequest,
    _Out_ SECL_RESPONSE *pResponse)
{
    HANDLE hCaller = NULL;
    HANDLE hClientToken = NULL;
    HANDLE hToken = NULL;
    PROCESS_INFORMATION ProcessInfo = {0};
    PROFILEINFOW ProfileInfo = {0};
    PVOID pEnvironment = NULL;
    STARTUPINFOW StartupInfo;
    PTOKEN_USER pCallerUser = NULL;
    PTOKEN_GROUPS pCallerGroups = NULL;
    PTOKEN_USER pTokenUser = NULL;
    TOKEN_GROUPS LogonGroup = {0};
    WCHAR DefaultDesktop[] = L"WinSta0\\Default";
    BYTE AdministratorsSid[SECURITY_MAX_SID_SIZE];
    DWORD SessionId = 0;
    DWORD dwError = ERROR_SUCCESS;
    DWORD dwLastError;
    DWORD dwLength;
    DWORD dwCreationFlags;
    DWORD cbAdministratorsSid = sizeof(AdministratorsSid);
    DWORD cchUser = MAX_PATH;
    DWORD cchDomain = MAX_PATH;
    WCHAR User[MAX_PATH];
    WCHAR Domain[MAX_PATH];
    SID_NAME_USE SidType;
    BOOL bImpersonating = FALSE;
    BOOL bAdmin = FALSE;
    BOOL bNoPassword;
    ULONG i;

    if (!SeclOpenCaller(hBinding,
                        pRequest->dwProcessId,
                        PROCESS_DUP_HANDLE,
                        &hCaller,
                        &SessionId))
    {
        dwError = GetLastError();
        goto cleanup;
    }

    if (RpcImpersonateClient(hBinding) != RPC_S_OK)
    {
        dwError = ERROR_ACCESS_DENIED;
        goto cleanup;
    }
    bImpersonating = TRUE;

    if (!OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, TRUE, &hClientToken))
    {
        dwError = GetLastError();
        goto cleanup;
    }

    if (!GetTokenInformation(hClientToken, TokenUser, NULL, 0, &dwLength))
    {
        dwLastError = GetLastError();
        if (dwLastError != ERROR_INSUFFICIENT_BUFFER)
        {
            dwError = dwLastError;
            goto cleanup;
        }
    }
    else
    {
        dwError = ERROR_INVALID_PARAMETER;
        goto cleanup;
    }

    pCallerUser = HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, dwLength);
    if (pCallerUser == NULL)
    {
        dwError = ERROR_NOT_ENOUGH_MEMORY;
        goto cleanup;
    }

    if (!GetTokenInformation(hClientToken, TokenUser, pCallerUser, dwLength, &dwLength))
    {
        dwError = GetLastError();
        goto cleanup;
    }

    if (!GetTokenInformation(hClientToken, TokenGroups, NULL, 0, &dwLength))
    {
        dwLastError = GetLastError();
        if (dwLastError != ERROR_INSUFFICIENT_BUFFER)
        {
            dwError = dwLastError;
            goto cleanup;
        }
    }
    else
    {
        dwError = ERROR_INVALID_PARAMETER;
        goto cleanup;
    }

    pCallerGroups = HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, dwLength);
    if (pCallerGroups == NULL)
    {
        dwError = ERROR_NOT_ENOUGH_MEMORY;
        goto cleanup;
    }

    if (!GetTokenInformation(hClientToken, TokenGroups, pCallerGroups, dwLength, &dwLength))
    {
        dwError = GetLastError();
        goto cleanup;
    }

    RpcRevertToSelf();
    bImpersonating = FALSE;

    if (!CreateWellKnownSid(WinBuiltinAdministratorsSid,
                            NULL,
                            AdministratorsSid,
                            &cbAdministratorsSid))
    {
        dwError = GetLastError();
        goto cleanup;
    }

    for (i = 0; i < pCallerGroups->GroupCount; i++)
    {
        if (EqualSid(pCallerGroups->Groups[i].Sid, AdministratorsSid))
        {
            bAdmin = TRUE;
        }
        else if ((pCallerGroups->Groups[i].Attributes & SE_GROUP_LOGON_ID) == SE_GROUP_LOGON_ID)
        {
            /* The caller's logon SID is what opens its window station and desktop to the new process */
            LogonGroup.GroupCount = 1;
            LogonGroup.Groups[0].Sid = pCallerGroups->Groups[i].Sid;
            LogonGroup.Groups[0].Attributes = SE_GROUP_MANDATORY | SE_GROUP_ENABLED |
                                              SE_GROUP_ENABLED_BY_DEFAULT;
        }
    }
    if (!bAdmin)
    {
        dwError = ERROR_ACCESS_DENIED;
        goto cleanup;
    }

    bNoPassword = pRequest->Password == NULL || pRequest->Password[0] == L'\0';

    if (!LookupAccountSidW(NULL,
                           pCallerUser->User.Sid,
                           User,
                           &cchUser,
                           Domain,
                           &cchDomain,
                           &SidType))
    {
        dwError = GetLastError();
        goto cleanup;
    }

    if (!LogonUserExExW(User,
                        Domain,
                        bNoPassword ? L"" : pRequest->Password,
                        LOGON32_LOGON_BATCH,
                        LOGON32_PROVIDER_DEFAULT,
                        LogonGroup.GroupCount != 0 ? &LogonGroup : NULL,
                        &hToken,
                        NULL,
                        NULL,
                        NULL,
                        NULL))
    {
        dwError = GetLastError();
        Sleep(2000);
        goto cleanup;
    }

    if (bNoPassword)
    {
        /* The empty password is right, but it must never give administrator rights */
        dwError = ERROR_ACCOUNT_RESTRICTION;
        goto cleanup;
    }

    if (!GetTokenInformation(hToken, TokenUser, NULL, 0, &dwLength))
    {
        dwLastError = GetLastError();
        if (dwLastError != ERROR_INSUFFICIENT_BUFFER)
        {
            dwError = dwLastError;
            goto cleanup;
        }
    }
    else
    {
        dwError = ERROR_INVALID_PARAMETER;
        goto cleanup;
    }

    pTokenUser = HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, dwLength);
    if (pTokenUser == NULL)
    {
        dwError = ERROR_NOT_ENOUGH_MEMORY;
        goto cleanup;
    }

    if (!GetTokenInformation(hToken, TokenUser, pTokenUser, dwLength, &dwLength))
    {
        dwError = GetLastError();
        goto cleanup;
    }

    if (!EqualSid(pTokenUser->User.Sid, pCallerUser->User.Sid))
    {
        dwError = ERROR_ACCESS_DENIED;
        goto cleanup;
    }

    if (!SetTokenInformation(hToken, TokenSessionId, &SessionId, sizeof(SessionId)))
    {
        dwError = GetLastError();
        goto cleanup;
    }

    ProfileInfo.dwSize = sizeof(ProfileInfo);
    ProfileInfo.lpUserName = User;
    if (!LoadUserProfileW(hToken, &ProfileInfo))
    {
        dwError = GetLastError();
        goto cleanup;
    }

    if (!CreateEnvironmentBlock(&pEnvironment, hToken, FALSE))
    {
        dwError = GetLastError();
        goto cleanup;
    }

    ZeroMemory(&StartupInfo, sizeof(StartupInfo));
    StartupInfo.cb = sizeof(StartupInfo);
    /* A console caller names no desktop, and a new logon would then get a station nobody sees */
    StartupInfo.lpDesktop = pRequest->Desktop != NULL ? pRequest->Desktop : DefaultDesktop;

    dwCreationFlags = (pRequest->dwCreationFlags &
                       (CREATE_NEW_CONSOLE | CREATE_NO_WINDOW |
                        CREATE_NEW_PROCESS_GROUP | CREATE_DEFAULT_ERROR_MODE)) |
                      CREATE_UNICODE_ENVIRONMENT;
    /* CreateProcessWithLogonW always asks for a console, which would win over a hidden one */
    if (dwCreationFlags & CREATE_NO_WINDOW)
        dwCreationFlags &= ~CREATE_NEW_CONSOLE;

    if (!CreateProcessAsUserW(hToken,
                              pRequest->ApplicationName,
                              pRequest->CommandLine,
                              NULL,
                              NULL,
                              FALSE,
                              dwCreationFlags,
                              pEnvironment,
                              pRequest->CurrentDirectory,
                              &StartupInfo,
                              &ProcessInfo))
    {
        dwError = GetLastError();
        goto cleanup;
    }

    if (!DuplicateHandle(GetCurrentProcess(),
                         ProcessInfo.hProcess,
                         hCaller,
                         (PHANDLE)&pResponse->hProcess,
                         SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                         FALSE,
                         0))
    {
        dwError = GetLastError();
        goto cleanup;
    }

    if (!DuplicateHandle(GetCurrentProcess(),
                         ProcessInfo.hThread,
                         hCaller,
                         (PHANDLE)&pResponse->hThread,
                         SYNCHRONIZE | THREAD_QUERY_LIMITED_INFORMATION,
                         FALSE,
                         0))
    {
        dwError = GetLastError();
        goto cleanup;
    }

    pResponse->dwProcessId = ProcessInfo.dwProcessId;
    pResponse->dwThreadId = ProcessInfo.dwThreadId;

cleanup:
    if (bImpersonating)
        RpcRevertToSelf();

    if (pEnvironment != NULL)
        DestroyEnvironmentBlock(pEnvironment);

    if (ProfileInfo.hProfile != NULL)
        UnloadUserProfile(hToken, ProfileInfo.hProfile);

    if (hToken != NULL)
        CloseHandle(hToken);

    if (ProcessInfo.hThread != NULL)
        CloseHandle(ProcessInfo.hThread);

    if (ProcessInfo.hProcess != NULL)
        CloseHandle(ProcessInfo.hProcess);

    if (hClientToken != NULL)
        CloseHandle(hClientToken);

    if (hCaller != NULL)
        CloseHandle(hCaller);

    if (pTokenUser != NULL)
        HeapFree(GetProcessHeap(), 0, pTokenUser);

    if (pCallerGroups != NULL)
        HeapFree(GetProcessHeap(), 0, pCallerGroups);

    if (pCallerUser != NULL)
        HeapFree(GetProcessHeap(), 0, pCallerUser);

    return dwError;
}


VOID
__stdcall
SeclCreateProcessWithLogonW(
    _In_ handle_t hBinding,
    _In_ SECL_REQUEST *pRequest,
    _Out_ SECL_RESPONSE *pResponse)
{
    STARTUPINFOW StartupInfo;
    PROCESS_INFORMATION ProcessInfo = {0};

    PROFILEINFOW ProfileInfo;
    PVOID pEnvironment = NULL;
    DWORD dwCreationFlags;
    HANDLE hToken = NULL;
    HANDLE hTargetProcessHandle = NULL;
    DWORD SessionId;

    ULONG dwError = ERROR_SUCCESS;
    BOOL rc;

    TRACE("SeclCreateProcessWithLogonW(%p %p %p)\n", hBinding, pRequest, pResponse);

    ZeroMemory(&ProfileInfo, sizeof(ProfileInfo));

    if (pRequest != NULL)
    {
        TRACE("Username: '%S'\n", pRequest->Username);
        TRACE("Domain: '%S'\n", pRequest->Domain);
        TRACE("ApplicationName: '%S'\n", pRequest->ApplicationName);
        TRACE("CommandLine: '%S'\n", pRequest->CommandLine);
        TRACE("CurrentDirectory: '%S'\n", pRequest->CurrentDirectory);
        TRACE("LogonFlags: 0x%lx\n", pRequest->dwLogonFlags);
        TRACE("CreationFlags: 0x%lx\n", pRequest->dwCreationFlags);
        TRACE("ProcessId: %lu\n", pRequest->dwProcessId);
    }

    if (pRequest != NULL && pResponse != NULL &&
        (pRequest->dwLogonFlags & SECL_LOGON_ELEVATE))
    {
        pResponse->dwError = SeclElevate(hBinding, pRequest, pResponse);
        goto end;
    }

    if (!SeclOpenCaller(hBinding,
                        pRequest->dwProcessId,
                        pRequest->hToken != 0 ? PROCESS_DUP_HANDLE | PROCESS_CREATE_PROCESS : PROCESS_DUP_HANDLE,
                        &hTargetProcessHandle,
                        &SessionId))
    {
        dwError = GetLastError();
        WARN("Opening the caller failed with Error %lu\n", dwError);
        goto done;
    }

    /* Logon */
    if (pRequest->hToken != 0)
    {
        rc = SeclTakeCallerToken(hBinding,
                                 pRequest,
                                 &hToken);
    }
    else
    {
        rc = LogonUser(pRequest->Username,
                       pRequest->Domain,
                       pRequest->Password,
                       LOGON32_LOGON_INTERACTIVE,
                       LOGON32_PROVIDER_DEFAULT,
                       &hToken);
    }
    if (rc == FALSE)
    {
        dwError = GetLastError();
        WARN("LogonUser() failed with Error %lu\n", dwError);
        goto done;
    }

    if (!SetTokenInformation(hToken, TokenSessionId, &SessionId, sizeof(SessionId)))
    {
        dwError = GetLastError();
        WARN("Setting the token session failed with Error %lu\n", dwError);
        goto done;
    }

    /* Load the user profile */
    if (pRequest->dwLogonFlags & LOGON_WITH_PROFILE)
    {
        ProfileInfo.dwSize = sizeof(ProfileInfo);
        ProfileInfo.lpUserName = pRequest->Username;

        rc = LoadUserProfileW(hToken,
                              &ProfileInfo);
        if (rc == FALSE)
        {
            dwError = GetLastError();
            WARN("LoadUserProfile() failed with Error %lu\n", dwError);
            goto done;
        }
    }

    /* Initialize the startup information */
    ZeroMemory(&StartupInfo, sizeof(StartupInfo));
    StartupInfo.cb = sizeof(StartupInfo);
    StartupInfo.lpDesktop = pRequest->Desktop;

    /* FIXME: Get the rest of the startup info from the caller */
    /* TODO: give the user access to the window station and desktop the process is started on */

    /* Without an environment of its own, the process gets the one made from the user's profile */
    dwCreationFlags = pRequest->dwCreationFlags;
    rc = TRUE;
    if (pRequest->Environment == NULL)
    {
        rc = CreateEnvironmentBlock(&pEnvironment, hToken, FALSE);
        dwCreationFlags |= CREATE_UNICODE_ENVIRONMENT;
    }

    /* Create Process */
    if (rc && pRequest->hToken != 0)
    {
        rc = SeclCreateTokenProcess(hToken,
                                    pRequest,
                                    hTargetProcessHandle,
                                    dwCreationFlags,
                                    pEnvironment ? pEnvironment : pRequest->Environment,
                                    &StartupInfo,
                                    &ProcessInfo);
    }
    else if (rc)
    {
        rc = CreateProcessAsUserW(hToken,
                                  pRequest->ApplicationName,
                                  pRequest->CommandLine,
                                  NULL,  // lpProcessAttributes,
                                  NULL,  // lpThreadAttributes,
                                  FALSE, // bInheritHandles,
                                  dwCreationFlags,
                                  pEnvironment ? pEnvironment : pRequest->Environment,
                                  pRequest->CurrentDirectory,
                                  &StartupInfo,
                                  &ProcessInfo);
    }
    if (rc == FALSE)
    {
        dwError = GetLastError();
        WARN("CreateProcessAsUser() failed with Error %lu\n", dwError);
        goto done;
    }

    /* Return process info to the caller */
    if (pResponse != NULL)
    {
        DuplicateHandle(GetCurrentProcess(),
                        ProcessInfo.hProcess,
                        hTargetProcessHandle,
                        (PHANDLE)&pResponse->hProcess,
                        0,
                        FALSE,
                        DUPLICATE_SAME_ACCESS);

        DuplicateHandle(GetCurrentProcess(),
                        ProcessInfo.hThread,
                        hTargetProcessHandle,
                        (PHANDLE)&pResponse->hThread,
                        0,
                        FALSE,
                        DUPLICATE_SAME_ACCESS);

        pResponse->dwProcessId = ProcessInfo.dwProcessId;
        pResponse->dwThreadId = ProcessInfo.dwThreadId;
    }

done:
    if (pEnvironment != NULL)
        DestroyEnvironmentBlock(pEnvironment);

    if (hTargetProcessHandle)
        CloseHandle(hTargetProcessHandle);

    if (ProcessInfo.hThread)
        CloseHandle(ProcessInfo.hThread);

    if (ProcessInfo.hProcess)
        CloseHandle(ProcessInfo.hProcess);

    if (ProfileInfo.hProfile != NULL)
        UnloadUserProfile(hToken, ProfileInfo.hProfile);

    if (hToken != NULL)
        CloseHandle(hToken);

    if (pResponse != NULL)
        pResponse->dwError = dwError;

end:
    if (pRequest != NULL && pRequest->Password != NULL)
        SecureZeroMemory(pRequest->Password,
                         (wcslen(pRequest->Password) + 1) * sizeof(WCHAR));
}
