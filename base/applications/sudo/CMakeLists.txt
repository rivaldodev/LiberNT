add_executable(sudo sudo.c sudoargs.c sudo.rc)
set_module_type(sudo win32cui UNICODE)
add_importlibs(sudo advapi32 user32 msvcrt kernel32)
add_cd_file(TARGET sudo DESTINATION reactos/system32 FOR all)
