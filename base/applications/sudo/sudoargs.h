#pragma once
#include <wchar.h>
#include <stddef.h>
typedef enum { SUDO_USAGE, SUDO_SHELL, SUDO_COMMAND } SUDO_MODE;
/* Parses the raw command line of sudo.exe (as from GetCommandLineW).
 * Skips the program name, which may be quoted and may contain spaces.
 *   no arguments, "-h" or "--help" alone   -> SUDO_USAGE
 *   "su", "-s" or "-i" alone (exact case)  -> SUDO_SHELL
 *   anything else                          -> SUDO_COMMAND
 * For SUDO_COMMAND, *Command points INTO CmdLine at the first character of the
 * command, with quoting and trailing text untouched. Otherwise it is NULL.
 * Separators are spaces and tabs. Never writes to CmdLine, never allocates. */
SUDO_MODE SudoParse(const wchar_t *CmdLine, const wchar_t **Command);
