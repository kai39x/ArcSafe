#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <tlhelp32.h>
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <share.h>
#include <wchar.h>

/* Lab only. Break at the GUI's allocation API before it trims .002 during cut 2. */
static FILE *trace;
static DWORD64 breakpoint;

static DWORD fail(const char *operation) {
    fprintf(trace, "%s failed (%lu)\n", operation, GetLastError());
    return 1;
}

static BYTE original;
static BOOL patch_byte(HANDLE process, BYTE byte) {
    return WriteProcessMemory(process, (LPVOID)(uintptr_t)breakpoint, &byte, 1, NULL) &&
           FlushInstructionCache(process, (LPCVOID)(uintptr_t)breakpoint, 1);
}
static BOOL install(DWORD pid, HANDLE process) {
    FARPROC proc = GetProcAddress(GetModuleHandleW(L"ntdll.dll"), "NtSetInformationFile");
    MEMORY_BASIC_INFORMATION image;
    if (!proc || !VirtualQuery((LPCVOID)(uintptr_t)proc, &image, sizeof(image))) return FALSE;
    wchar_t file[260];
    DWORD length = GetModuleFileNameW((HMODULE)image.AllocationBase, file, _countof(file));
    if (!length || length >= (DWORD)_countof(file)) return FALSE;
    const wchar_t *module_name = wcsrchr(file, L'\\');
    if (!module_name) return FALSE;
    HANDLE modules = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, pid);
    if (modules == INVALID_HANDLE_VALUE) return FALSE;
    MODULEENTRY32W module = {0};
    module.dwSize = sizeof(module);
    for (BOOL ok = Module32FirstW(modules, &module); ok; ok = Module32NextW(modules, &module)) {
        if (_wcsicmp(module.szModule, module_name + 1) == 0) {
            breakpoint = (DWORD64)(uintptr_t)module.modBaseAddr + ((uintptr_t)proc - (uintptr_t)image.AllocationBase);
            break;
        }
    }
    CloseHandle(modules);
    fprintf(trace, "breakpoint=%llx pid=%lu\n", breakpoint, pid);
    if (!breakpoint) return FALSE;
    return ReadProcessMemory(process, (LPCVOID)(uintptr_t)breakpoint, &original, 1, NULL) &&
        patch_byte(process, 0xcc);
}

int wmain(int argc, wchar_t **argv) {
    trace = _wfsopen(L"C:\\ArcSafeLab\\work\\debug.log", L"w", _SH_DENYNO);
    if (!trace) return 1;
    setvbuf(trace, NULL, _IONBF, 0);
    if (argc != 2 || wcsncmp(argv[1], L"R:\\ArcSafeCases\\ArcSafe-", 24) != 0) return (int)fail("case path");
    const wchar_t *app = L"C:\\ArcSafeLab\\arcsafe-gui.exe";
    STARTUPINFOW start = {0};
    start.cb = sizeof(start);
    PROCESS_INFORMATION child = {0};
    if (!CreateProcessW(app, NULL, NULL, NULL, FALSE, DEBUG_ONLY_THIS_PROCESS,
                        NULL, L"C:\\ArcSafeLab", &start, &child)) return (int)fail("CreateProcessW");
    CloseHandle(child.hThread);
    fprintf(trace, "GUI pid=%lu\n", child.dwProcessId);
    wchar_t expected[260];
    swprintf_s(expected, _countof(expected), L"\\\\?\\%ls\\source.zip.002", argv[1]);
    BOOL saw_first_cut = FALSE;
    DWORD stepping = 0;
    for (;;) {
        DEBUG_EVENT event;
        if (!WaitForDebugEvent(&event, INFINITE)) return (int)fail("WaitForDebugEvent");
        DWORD status = DBG_CONTINUE;
        if (event.dwDebugEventCode == CREATE_PROCESS_DEBUG_EVENT && event.u.CreateProcessInfo.hFile) {
            CloseHandle(event.u.CreateProcessInfo.hFile);
        } else if (event.dwDebugEventCode == LOAD_DLL_DEBUG_EVENT && event.u.LoadDll.hFile) {
            CloseHandle(event.u.LoadDll.hFile);
        } else if (event.dwDebugEventCode == EXCEPTION_DEBUG_EVENT) {
            EXCEPTION_RECORD e = event.u.Exception.ExceptionRecord;
            status = DBG_EXCEPTION_NOT_HANDLED;
            if (!breakpoint && e.ExceptionCode == EXCEPTION_BREAKPOINT) {
                if (!install(child.dwProcessId, child.hProcess)) return (int)fail("install breakpoint");
                fprintf(trace, "READY software breakpoint\n");
                status = DBG_CONTINUE;
            } else if (stepping == event.dwThreadId && e.ExceptionCode == EXCEPTION_SINGLE_STEP) {
                if (!patch_byte(child.hProcess, 0xcc)) return (int)fail("restore breakpoint");
                stepping = 0;
                status = DBG_CONTINUE;
            } else if (e.ExceptionCode == EXCEPTION_BREAKPOINT && (DWORD64)(uintptr_t)e.ExceptionAddress == breakpoint) {
                HANDLE thread = OpenThread(THREAD_GET_CONTEXT | THREAD_SET_CONTEXT, FALSE, event.dwThreadId);
                if (!thread) return (int)fail("OpenThread");
                CONTEXT ctx = {0};
                ctx.ContextFlags = CONTEXT_CONTROL | CONTEXT_INTEGER;
                if (!GetThreadContext(thread, &ctx)) return (int)fail("GetThreadContext");
                // NtSetInformationFile takes the information class as its fifth x64 argument.
                ULONG info_class;
                if (!ReadProcessMemory(child.hProcess, (LPCVOID)(uintptr_t)(ctx.Rsp + 40), &info_class, sizeof(info_class), NULL)) return (int)fail("read class");
                const ULONG file_allocation_information = 19;
                if (info_class == file_allocation_information) {
                    FILE_ALLOCATION_INFO request;
                    HANDLE copy;
                    wchar_t path[260];
                    if (!ReadProcessMemory(child.hProcess, (LPCVOID)(uintptr_t)ctx.R8, &request, sizeof(request), NULL)) return (int)fail("read allocation request");
                    if (!DuplicateHandle(child.hProcess, (HANDLE)(uintptr_t)ctx.Rcx, GetCurrentProcess(), &copy,
                                         0, FALSE, DUPLICATE_SAME_ACCESS)) return (int)fail("read source handle");
                    DWORD len = GetFinalPathNameByHandleW(copy, path, _countof(path), FILE_NAME_NORMALIZED);
                    if (len && len < (DWORD)_countof(path) && _wcsicmp(path, expected) == 0) {
                        FILE_STANDARD_INFO info;
                        if (!GetFileInformationByHandleEx(copy, FileStandardInfo, &info, sizeof(info))) return (int)fail("read source EOF");
                        fprintf(trace, "part=2 request=%lld eof=%lld allocated=%lld\n", request.AllocationSize.QuadPart,
                                info.EndOfFile.QuadPart, info.AllocationSize.QuadPart);
                        if (request.AllocationSize.QuadPart > 0) saw_first_cut = TRUE;
                        if (saw_first_cut && request.AllocationSize.QuadPart == 0 && info.EndOfFile.QuadPart == 0) {
                            CloseHandle(copy);
                            FILE *signal;
                            if (_wfopen_s(&signal, L"C:\\ArcSafeLab\\work\\armed.tmp", L"w")) return (int)fail("create checkpoint signal");
                            fprintf(signal, "{\"guiPid\":%lu,\"cut\":2,\"boundary\":\"PartTruncated\",\"part\":2,\"eof\":0,\"allocated\":%lld}\n",
                                    child.dwProcessId, info.AllocationSize.QuadPart);
                            if (fclose(signal) || !MoveFileW(L"C:\\ArcSafeLab\\work\\armed.tmp", L"C:\\ArcSafeLab\\work\\armed.json")) return (int)fail("publish checkpoint signal");
                            // Do not acknowledge the debug event. The process stays paused until VM power-off.
                            Sleep(INFINITE);
                        }
                    }
                    CloseHandle(copy);
                }
                if (!patch_byte(child.hProcess, original)) return (int)fail("restore original byte");
                ctx.ContextFlags = CONTEXT_CONTROL;
                ctx.EFlags |= 0x100; /* step one original instruction then restore breakpoint */
                ctx.Rip = breakpoint;
                stepping = event.dwThreadId;
                if (!SetThreadContext(thread, &ctx)) return (int)fail("continue past breakpoint");
                CloseHandle(thread);
                status = DBG_CONTINUE;
            }
        } else if (event.dwDebugEventCode == EXIT_PROCESS_DEBUG_EVENT) {
            fprintf(trace, "GUI exited with %lu\n", event.u.ExitProcess.dwExitCode);
            return 1;
        }
        if (!ContinueDebugEvent(event.dwProcessId, event.dwThreadId, status)) return (int)fail("ContinueDebugEvent");
    }
}
