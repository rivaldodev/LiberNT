/*
 * PROJECT:     LiberNT Secondary Logon
 * LICENSE:     GPL-3.0-or-later (https://spdx.org/licenses/GPL-3.0-or-later)
 * PURPOSE:     Private flag that asks the service for an elevated process
 */

#pragma once

/* dwLogonFlags of CreateProcessWithLogonW: run as the caller, elevated. Only the password is used to log on */
#define SECL_LOGON_ELEVATE 0x80000000
