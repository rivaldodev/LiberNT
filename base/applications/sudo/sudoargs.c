#include "sudoargs.h"

static int IsSeparator(wchar_t c)
{
    return c == L' ' || c == L'\t';
}

SUDO_MODE SudoParse(const wchar_t *CmdLine, const wchar_t **Command)
{
    const wchar_t *p = CmdLine;
    const wchar_t *start;
    size_t length;

    if (Command != NULL)
        *Command = NULL;

    if (CmdLine == NULL)
        return SUDO_USAGE;

    /* Skip the program name.  A quoted name can contain separators. */
    while (IsSeparator(*p))
        ++p;

    if (*p == L'"') {
        ++p;
        while (*p != L'\0' && *p != L'"')
            ++p;
        if (*p == L'\0')
            return SUDO_USAGE;
        ++p;
    } else {
        while (*p != L'\0' && !IsSeparator(*p))
            ++p;
    }

    while (IsSeparator(*p))
        ++p;

    if (*p == L'\0')
        return SUDO_USAGE;

    /* Keep the original pointer so the command substring is not changed. */
    start = p;
    while (*p != L'\0' && !IsSeparator(*p))
        ++p;
    length = (size_t)(p - start);

    while (IsSeparator(*p))
        ++p;

    /* More than one argument means that the whole argument string is a command. */
    if (*p != L'\0') {
        if (Command != NULL)
            *Command = start;
        return SUDO_COMMAND;
    }

    if ((length == 2 && start[0] == L'-' && start[1] == L'h') ||
        (length == 6 && start[0] == L'-' && start[1] == L'-' &&
         start[2] == L'h' && start[3] == L'e' && start[4] == L'l' &&
         start[5] == L'p'))
        return SUDO_USAGE;

    if ((length == 2 && start[0] == L's' && start[1] == L'u') ||
        (length == 2 && start[0] == L'-' && start[1] == L's') ||
        (length == 2 && start[0] == L'-' && start[1] == L'i'))
        return SUDO_SHELL;

    if (Command != NULL)
        *Command = start;
    return SUDO_COMMAND;
}
