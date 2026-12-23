/*
 * PROJECT:     Local Security Authority (LSA) Server
 * LICENSE:     GPL-2.0-or-later (https://spdx.org/licenses/GPL-2.0-or-later)
 * PURPOSE:     Weakening of an administrator's interactive logon
 */

#include "lsasrv.h"
#include "limited.h"

BOOLEAN
LsapLimitGroups(
    _Inout_opt_ PTOKEN_GROUPS Groups,
    _In_opt_ PSID User)
{
    ULONG i;
    PUCHAR subAuthorityCount;
    PSID_IDENTIFIER_AUTHORITY identifierAuthority;
    PULONG rid;
    PSID sid;
    BOOLEAN foundEnabled;

    if (Groups == NULL || User == NULL)
    {
        return FALSE;
    }

    subAuthorityCount = RtlSubAuthorityCountSid(User);
    identifierAuthority = RtlIdentifierAuthoritySid(User);
    if (subAuthorityCount != NULL && identifierAuthority != NULL &&
        *subAuthorityCount == 1 &&
        identifierAuthority->Value[0] == 0 &&
        identifierAuthority->Value[1] == 0 &&
        identifierAuthority->Value[2] == 0 &&
        identifierAuthority->Value[3] == 0 &&
        identifierAuthority->Value[4] == 0 &&
        identifierAuthority->Value[5] == 5)
    {
        rid = RtlSubAuthoritySid(User, 0);
        if (rid != NULL && (*rid == 18 || *rid == 19 || *rid == 20))
        {
            return FALSE;
        }
    }

    foundEnabled = FALSE;
    for (i = 0; i < Groups->GroupCount; i++)
    {
        sid = Groups->Groups[i].Sid;
        if (sid != NULL && LsapAdministratorsSid != NULL &&
            RtlEqualSid(sid, LsapAdministratorsSid) &&
            (Groups->Groups[i].Attributes & SE_GROUP_ENABLED) != 0)
        {
            foundEnabled = TRUE;
            break;
        }
    }

    if (!foundEnabled)
    {
        return FALSE;
    }

    for (i = 0; i < Groups->GroupCount; i++)
    {
        sid = Groups->Groups[i].Sid;
        if (sid == NULL)
        {
            continue;
        }

        if ((Groups->Groups[i].Attributes & SE_GROUP_INTEGRITY) != 0)
        {
            subAuthorityCount = RtlSubAuthorityCountSid(sid);
            if (subAuthorityCount != NULL && *subAuthorityCount > 0)
            {
                rid = RtlSubAuthoritySid(sid, (ULONG)(*subAuthorityCount - 1));
                if (rid != NULL && *rid > SECURITY_MANDATORY_MEDIUM_RID)
                {
                    *rid = SECURITY_MANDATORY_MEDIUM_RID;
                }
            }
        }

        if (LsapAdministratorsSid != NULL &&
            RtlEqualSid(sid, LsapAdministratorsSid))
        {
            Groups->Groups[i].Attributes = SE_GROUP_USE_FOR_DENY_ONLY;
        }
    }

    return TRUE;
}

VOID
LsapLimitPrivileges(
    _Inout_opt_ PTOKEN_PRIVILEGES Privileges)
{
    ULONG oldCount;
    ULONG kept;
    ULONG i;

    if (Privileges == NULL)
    {
        return;
    }

    oldCount = Privileges->PrivilegeCount;
    kept = 0;

    for (i = 0; i < oldCount; i++)
    {
        if (Privileges->Privileges[i].Luid.HighPart == 0 &&
            (Privileges->Privileges[i].Luid.LowPart == 19 ||
             Privileges->Privileges[i].Luid.LowPart == 23 ||
             Privileges->Privileges[i].Luid.LowPart == 25 ||
             Privileges->Privileges[i].Luid.LowPart == 33 ||
             Privileges->Privileges[i].Luid.LowPart == 34))
        {
            if (kept != i)
            {
                Privileges->Privileges[kept] = Privileges->Privileges[i];
            }
            kept++;
        }
    }

    for (i = kept; i < oldCount; i++)
    {
        Privileges->Privileges[i].Luid.HighPart = 0;
        Privileges->Privileges[i].Luid.LowPart = 0;
        Privileges->Privileges[i].Attributes = 0;
    }

    Privileges->PrivilegeCount = kept;
}
