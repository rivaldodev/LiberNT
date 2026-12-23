#pragma once
/*
 * Weakens the groups of an administrator's interactive logon, in place.
 *
 * Does nothing and returns FALSE when Groups or User is NULL, when User is
 * S-1-5-18, S-1-5-19 or S-1-5-20 (exactly one subauthority under the NT
 * authority {0,0,0,0,0,5}), or when no entry equal to LsapAdministratorsSid
 * has SE_GROUP_ENABLED.
 *
 * Otherwise returns TRUE after:
 *  - setting Attributes of EVERY entry equal to LsapAdministratorsSid to
 *    exactly SE_GROUP_USE_FOR_DENY_ONLY;
 *  - lowering every entry that has SE_GROUP_INTEGRITY and whose RID (the last
 *    subauthority) is above SECURITY_MANDATORY_MEDIUM_RID to that RID. The RID
 *    is written into the SID the entry points to; Attributes stay the same.
 * All other entries and GroupCount stay untouched.
 */
BOOLEAN
LsapLimitGroups(
    _Inout_opt_ PTOKEN_GROUPS Groups,
    _In_opt_ PSID User);

/*
 * Keeps only these privileges (Luid.HighPart 0, LowPart given), compacting the
 * array in place, in the original order and with their Attributes unchanged:
 *   SeShutdown 19, SeChangeNotify 23, SeUndock 25,
 *   SeIncreaseWorkingSet 33, SeTimeZone 34
 * Updates PrivilegeCount and zeroes the entries that become unused.
 * NULL is allowed.
 */
VOID
LsapLimitPrivileges(
    _Inout_opt_ PTOKEN_PRIVILEGES Privileges);
