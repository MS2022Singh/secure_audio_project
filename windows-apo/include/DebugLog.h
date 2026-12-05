// Diagnostic messages, readable live with Sysinternals DebugView
// (run as Administrator, Capture > "Capture Global Win32"). Works inside audiodg.exe
// where file writes can be blocked. Never called per audio buffer (only on the first one).
#pragma once
#include <windows.h>
#include <cstdarg>
#include <cstdio>
#include <objbase.h>
#include <deque>
#include <mutex>
#include <string>

// The last lifecycle events, also written to status\apo_events.txt by the status thread so
// the app's Audio Diagnosis can show why Windows does (not) send audio through the APO.
struct DvrEventLog {
    std::mutex mutex;
    std::deque<std::wstring> lines;
    unsigned long long seq = 0;
};
inline DvrEventLog& DvrEvents() { static DvrEventLog log; return log; }

inline void DvrLog(const wchar_t* fmt, ...) {
    wchar_t msg[512];
    int n = _snwprintf_s(msg, _countof(msg), _TRUNCATE, L"[Diviora] pid=%lu tid=%lu ",
                         GetCurrentProcessId(), GetCurrentThreadId());
    if (n < 0) n = 0;
    va_list ap;
    va_start(ap, fmt);
    _vsnwprintf_s(msg + n, _countof(msg) - n, _TRUNCATE, fmt, ap);
    va_end(ap);
    OutputDebugStringW(msg);
    SYSTEMTIME t;
    GetLocalTime(&t);
    wchar_t line[560];
    _snwprintf_s(line, _countof(line), _TRUNCATE, L"%02u:%02u:%02u %s", t.wHour, t.wMinute, t.wSecond, msg + 10);
    auto& ev = DvrEvents();
    std::lock_guard<std::mutex> g(ev.mutex);
    ev.lines.emplace_back(line);
    while (ev.lines.size() > 200) ev.lines.pop_front();
    ev.seq++;
}

// "{xxxxxxxx-...}" for logging interface/class IDs.
struct DvrGuidStr {
    wchar_t s[40];
    explicit DvrGuidStr(REFGUID g) { if (!StringFromGUID2(g, s, 40)) s[0] = 0; }
};
