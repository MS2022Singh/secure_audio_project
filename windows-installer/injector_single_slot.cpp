// Diviora endpoint binder (Equalizer APO method: post-mix slot ,7).
//
//   injector_single_slot.exe                       bind DivioraAPO to the default speakers
//   injector_single_slot.exe --print-guid          print the default speakers' endpoint GUID
//   injector_single_slot.exe --dump [guid]         read-only: list FxProperties values + owner/DACL
//   injector_single_slot.exe --write <guid> <name> <sz|msz|dword|delete> [data]   (msz: items separated by |)
//                                                  set/delete one FxProperties value (used by restore)
//
// FxProperties keys are not writable by Administrators by default. Like Equalizer APO's
// configurator, we temporarily ADD an Administrators write entry to the existing
// permissions (taking ownership only if needed), write the value(s), and then restore
// the original owner and permissions exactly. Existing entries (Audiosrv,
// AudioEndpointBuilder, TrustedInstaller, ...) are never removed.
#include <windows.h>
#include <mmdeviceapi.h>
#include <aclapi.h>
#include <sddl.h>
#include <iostream>
#include <string>
#include <vector>

#pragma comment(lib, "ole32.lib")
#pragma comment(lib, "advapi32.lib")

static const wchar_t* kFxPropsRoot = L"{D04E05A6-594B-4fb6-A80D-01AF5EED7D1D}";
static const wchar_t* kDisableSysFxName = L"{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},5";
static const wchar_t* kDivioraClsid = L"{D1B100A1-8888-4444-9999-000000000001}";

// PKEY_Device_FriendlyName {a45c254e-df1c-4efd-8020-67d146a850e0},14 (local copy: no INITGUID needed).
static const PROPERTYKEY kPkeyFriendlyName =
    { { 0xa45c254e, 0xdf1c, 0x4efd, { 0x80, 0x20, 0x67, 0xd1, 0x46, 0xa8, 0x50, 0xe0 } }, 14 };

static std::wstring FxSubKey(const std::wstring& guid) {
    return L"SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\MMDevices\\Audio\\Render\\" + guid + L"\\FxProperties";
}

// ---------------------------------------------------------------- default endpoint
static bool GetDefaultEndpoint(std::wstring& guid, std::wstring& name) {
    IMMDeviceEnumerator* pEnum = nullptr;
    if (FAILED(CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr, CLSCTX_ALL, __uuidof(IMMDeviceEnumerator), (void**)&pEnum)) || !pEnum)
        return false;
    IMMDevice* pDevice = nullptr;
    HRESULT hr = pEnum->GetDefaultAudioEndpoint(eRender, eConsole, &pDevice);
    pEnum->Release();
    if (FAILED(hr) || !pDevice) return false;
    LPWSTR id = nullptr;
    pDevice->GetId(&id);
    std::wstring full = id ? id : L"";
    if (id) CoTaskMemFree(id);
    IPropertyStore* store = nullptr;
    name = L"Default Device";
    if (SUCCEEDED(pDevice->OpenPropertyStore(STGM_READ, &store)) && store) {
        PROPVARIANT v; PropVariantInit(&v);
        if (SUCCEEDED(store->GetValue(kPkeyFriendlyName, &v)) && v.vt == VT_LPWSTR && v.pwszVal) name = v.pwszVal;
        PropVariantClear(&v);
        store->Release();
    }
    pDevice->Release();
    size_t o = full.rfind(L'{'), c = full.rfind(L'}');
    if (o == std::wstring::npos || c == std::wstring::npos || c < o) return false;
    guid = full.substr(o, c - o + 1);
    return true;
}

// ---------------------------------------------------------------- permission guard
static bool EnablePrivilege(LPCWSTR priv) {
    HANDLE tok = nullptr;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &tok)) return false;
    TOKEN_PRIVILEGES tp{};
    tp.PrivilegeCount = 1;
    tp.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
    bool ok = LookupPrivilegeValueW(nullptr, priv, &tp.Privileges[0].Luid) &&
              AdjustTokenPrivileges(tok, FALSE, &tp, sizeof(tp), nullptr, nullptr) &&
              GetLastError() == ERROR_SUCCESS;
    CloseHandle(tok);
    return ok;
}

struct AccessGuard {
    std::wstring objName;            // "MACHINE\\SOFTWARE\\..."
    PSECURITY_DESCRIPTOR sd = nullptr;
    PSID owner = nullptr;
    PACL dacl = nullptr;
    bool daclProtected = false;
    bool ownerChanged = false;
    bool daclChanged = false;

    ~AccessGuard() { Restore(); if (sd) LocalFree(sd); }

    void Restore() {
        if (daclChanged) {
            DWORD flags = DACL_SECURITY_INFORMATION |
                (daclProtected ? PROTECTED_DACL_SECURITY_INFORMATION : UNPROTECTED_DACL_SECURITY_INFORMATION);
            DWORD rc = SetNamedSecurityInfoW(&objName[0], SE_REGISTRY_KEY, flags, nullptr, nullptr, dacl, nullptr);
            if (rc != ERROR_SUCCESS) std::wcerr << L"[!] Could not restore permissions (err=" << rc << L")" << std::endl;
            daclChanged = false;
        }
        if (ownerChanged) {
            DWORD rc = SetNamedSecurityInfoW(&objName[0], SE_REGISTRY_KEY, OWNER_SECURITY_INFORMATION, owner, nullptr, nullptr, nullptr);
            if (rc != ERROR_SUCCESS) std::wcerr << L"[!] Could not restore owner (err=" << rc << L")" << std::endl;
            ownerChanged = false;
        }
    }
};

// Open FxProperties for writing; if denied, add a temporary Administrators entry.
static LONG OpenFxForWrite(const std::wstring& subKey, AccessGuard& g, HKEY* out) {
    LONG rc = RegOpenKeyExW(HKEY_LOCAL_MACHINE, subKey.c_str(), 0, KEY_SET_VALUE | KEY_QUERY_VALUE, out);
    if (rc != ERROR_ACCESS_DENIED) return rc;

    g.objName = L"MACHINE\\" + subKey;
    if (GetNamedSecurityInfoW(g.objName.c_str(), SE_REGISTRY_KEY, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                              &g.owner, nullptr, &g.dacl, nullptr, &g.sd) != ERROR_SUCCESS)
        return ERROR_ACCESS_DENIED;
    SECURITY_DESCRIPTOR_CONTROL ctl = 0; DWORD rev = 0;
    GetSecurityDescriptorControl(g.sd, &ctl, &rev);
    g.daclProtected = (ctl & SE_DACL_PROTECTED) != 0;

    EnablePrivilege(SE_TAKE_OWNERSHIP_NAME);
    EnablePrivilege(SE_RESTORE_NAME);   // needed to give ownership back to SYSTEM/TrustedInstaller

    BYTE adminsBuf[SECURITY_MAX_SID_SIZE]; DWORD adminsLen = sizeof(adminsBuf);
    if (!CreateWellKnownSid(WinBuiltinAdministratorsSid, nullptr, adminsBuf, &adminsLen)) return ERROR_ACCESS_DENIED;
    PSID admins = adminsBuf;

    EXPLICIT_ACCESSW ea{};
    ea.grfAccessPermissions = KEY_SET_VALUE | KEY_QUERY_VALUE;
    ea.grfAccessMode = GRANT_ACCESS;
    ea.grfInheritance = NO_INHERITANCE;
    ea.Trustee.TrusteeForm = TRUSTEE_IS_SID;
    ea.Trustee.TrusteeType = TRUSTEE_IS_GROUP;
    ea.Trustee.ptstrName = (LPWSTR)admins;
    PACL merged = nullptr;
    if (SetEntriesInAclW(1, &ea, g.dacl, &merged) != ERROR_SUCCESS) return ERROR_ACCESS_DENIED;

    DWORD flags = DACL_SECURITY_INFORMATION |
        (g.daclProtected ? PROTECTED_DACL_SECURITY_INFORMATION : UNPROTECTED_DACL_SECURITY_INFORMATION);
    DWORD s = SetNamedSecurityInfoW(&g.objName[0], SE_REGISTRY_KEY, flags, nullptr, nullptr, merged, nullptr);
    if (s == ERROR_ACCESS_DENIED) {
        // Need WRITE_DAC: take ownership first (restored afterwards).
        if (SetNamedSecurityInfoW(&g.objName[0], SE_REGISTRY_KEY, OWNER_SECURITY_INFORMATION, admins, nullptr, nullptr, nullptr) == ERROR_SUCCESS) {
            g.ownerChanged = true;
            s = SetNamedSecurityInfoW(&g.objName[0], SE_REGISTRY_KEY, flags, nullptr, nullptr, merged, nullptr);
        }
    }
    LocalFree(merged);
    if (s != ERROR_SUCCESS) { g.Restore(); return ERROR_ACCESS_DENIED; }
    g.daclChanged = true;
    return RegOpenKeyExW(HKEY_LOCAL_MACHINE, subKey.c_str(), 0, KEY_SET_VALUE | KEY_QUERY_VALUE, out);
}

// ---------------------------------------------------------------- modes
static int Dump(const std::wstring& guid) {
    std::wstring sub = FxSubKey(guid);
    std::wcout << L"Endpoint " << guid << L"\nKey HKLM\\" << sub << std::endl;
    PSECURITY_DESCRIPTOR sd = nullptr;
    if (GetNamedSecurityInfoW((L"MACHINE\\" + sub).c_str(), SE_REGISTRY_KEY, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                              nullptr, nullptr, nullptr, nullptr, &sd) == ERROR_SUCCESS) {
        LPWSTR sddl = nullptr;
        if (ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION, &sddl, nullptr)) {
            std::wcout << L"Security: " << sddl << std::endl;
            LocalFree(sddl);
        }
        LocalFree(sd);
    }
    HKEY k = nullptr;
    if (RegOpenKeyExW(HKEY_LOCAL_MACHINE, sub.c_str(), 0, KEY_QUERY_VALUE, &k) != ERROR_SUCCESS) {
        std::wcerr << L"[-] FxProperties not readable or missing." << std::endl;
        return 1;
    }
    for (DWORD i = 0;; ++i) {
        wchar_t name[256]; DWORD nameLen = 256, type = 0; BYTE data[2048]; DWORD dataLen = sizeof(data);
        LONG rc = RegEnumValueW(k, i, name, &nameLen, nullptr, &type, data, &dataLen);
        if (rc == ERROR_NO_MORE_ITEMS) break;
        if (rc != ERROR_SUCCESS) continue;
        std::wcout << L"  " << name << L" = ";
        if (type == REG_SZ || type == REG_EXPAND_SZ) std::wcout << reinterpret_cast<wchar_t*>(data);
        else if (type == REG_DWORD) std::wcout << L"dword:" << *reinterpret_cast<DWORD*>(data);
        else if (type == REG_MULTI_SZ) { for (wchar_t* p = (wchar_t*)data; *p; p += wcslen(p) + 1) std::wcout << p << L" | "; }
        else std::wcout << L"(type " << type << L", " << dataLen << L" bytes)";
        std::wcout << std::endl;
    }
    RegCloseKey(k);
    return 0;
}

static int WriteOne(const std::wstring& guid, const std::wstring& name, const std::wstring& kind, const std::wstring& data) {
    std::wstring sub = FxSubKey(guid);
    AccessGuard guard;
    HKEY k = nullptr;
    LONG rc = OpenFxForWrite(sub, guard, &k);
    if (rc != ERROR_SUCCESS) { std::wcerr << L"[-] Cannot open FxProperties for writing (err=" << rc << L")." << std::endl; return 1; }
    if (kind == L"delete") {
        rc = RegDeleteValueW(k, name.c_str());
        if (rc == ERROR_FILE_NOT_FOUND) rc = ERROR_SUCCESS;
    } else if (kind == L"dword") {
        DWORD v = static_cast<DWORD>(wcstoul(data.c_str(), nullptr, 10));
        rc = RegSetValueExW(k, name.c_str(), 0, REG_DWORD, (const BYTE*)&v, sizeof(v));
    } else if (kind == L"msz") {
        std::vector<wchar_t> buf;
        size_t start = 0;
        while (start <= data.size()) {
            size_t bar = data.find(L'|', start);
            std::wstring item = data.substr(start, bar == std::wstring::npos ? std::wstring::npos : bar - start);
            if (!item.empty()) { buf.insert(buf.end(), item.begin(), item.end()); buf.push_back(L'\0'); }
            if (bar == std::wstring::npos) break;
            start = bar + 1;
        }
        buf.push_back(L'\0');
        rc = RegSetValueExW(k, name.c_str(), 0, REG_MULTI_SZ, (const BYTE*)buf.data(), (DWORD)(buf.size() * sizeof(wchar_t)));
    } else if (kind == L"sz") {
        rc = RegSetValueExW(k, name.c_str(), 0, REG_SZ, (const BYTE*)data.c_str(), (DWORD)((data.size() + 1) * sizeof(wchar_t)));
    } else {
        rc = ERROR_INVALID_PARAMETER;
    }
    RegCloseKey(k);
    guard.Restore();
    std::wcout << (rc == ERROR_SUCCESS ? L"  [+] " : L"  [-] ") << kind << L" " << name << (rc == ERROR_SUCCESS ? L"" : L" FAILED") << std::endl;
    return rc == ERROR_SUCCESS ? 0 : 1;
}

// Remove Diviora from every effect value of one endpoint except `keep` (single slot).
// Single-slot values that are exactly Diviora are deleted; lists keep their other entries.
static int StripDiviora(HKEY k, const std::wstring& keep) {
    int changed = 0;
    std::vector<std::wstring> names;
    for (DWORD i = 0;; ++i) {
        wchar_t name[256]; DWORD nameLen = 256;
        LONG rc = RegEnumValueW(k, i, name, &nameLen, nullptr, nullptr, nullptr, nullptr);
        if (rc == ERROR_NO_MORE_ITEMS) break;
        if (rc == ERROR_SUCCESS) names.emplace_back(name);
    }
    for (const auto& n : names) {
        if (!keep.empty() && _wcsicmp(n.c_str(), keep.c_str()) == 0) continue;
        DWORD type = 0, len = 0;
        if (RegQueryValueExW(k, n.c_str(), nullptr, &type, nullptr, &len) != ERROR_SUCCESS) continue;
        if (type != REG_SZ && type != REG_MULTI_SZ) continue;
        std::vector<wchar_t> buf(len / sizeof(wchar_t) + 2, 0);
        if (RegQueryValueExW(k, n.c_str(), nullptr, &type, (BYTE*)buf.data(), &len) != ERROR_SUCCESS) continue;
        if (type == REG_SZ) {
            if (_wcsicmp(buf.data(), kDivioraClsid) == 0 && RegDeleteValueW(k, n.c_str()) == ERROR_SUCCESS) {
                std::wcout << L"    removed Diviora from " << n << std::endl; ++changed;
            }
            continue;
        }
        std::vector<std::wstring> items; bool had = false;
        for (const wchar_t* p = buf.data(); *p; p += wcslen(p) + 1) {
            if (_wcsicmp(p, kDivioraClsid) == 0) had = true; else items.emplace_back(p);
        }
        if (!had) continue;
        LONG rc;
        if (items.empty()) rc = RegDeleteValueW(k, n.c_str());
        else {
            std::vector<wchar_t> out;
            for (const auto& it : items) { out.insert(out.end(), it.begin(), it.end()); out.push_back(L'\0'); }
            out.push_back(L'\0');
            rc = RegSetValueExW(k, n.c_str(), 0, REG_MULTI_SZ, (const BYTE*)out.data(), (DWORD)(out.size() * sizeof(wchar_t)));
        }
        if (rc == ERROR_SUCCESS) { std::wcout << L"    removed Diviora from list " << n << std::endl; ++changed; }
    }
    return changed;
}

// Old Diviora versions left entries on other playback devices (e.g. VB-Audio Cable),
// where Windows still created Diviora. Remove them so only the chosen speakers use it.
static void CleanOtherEndpoints(const std::wstring& target) {
    const wchar_t* root = L"SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\MMDevices\\Audio\\Render";
    HKEY r = nullptr;
    if (RegOpenKeyExW(HKEY_LOCAL_MACHINE, root, 0, KEY_ENUMERATE_SUB_KEYS, &r) != ERROR_SUCCESS) return;
    std::vector<std::wstring> guids;
    for (DWORD i = 0;; ++i) {
        wchar_t name[128]; DWORD len = 128;
        LONG rc = RegEnumKeyExW(r, i, name, &len, nullptr, nullptr, nullptr, nullptr);
        if (rc == ERROR_NO_MORE_ITEMS) break;
        if (rc == ERROR_SUCCESS) guids.emplace_back(name);
    }
    RegCloseKey(r);
    for (const auto& g : guids) {
        if (_wcsicmp(g.c_str(), target.c_str()) == 0) continue;
        std::wstring sub = FxSubKey(g);
        // Read-only look first: only touch endpoints that actually mention Diviora.
        HKEY q = nullptr; bool mentions = false;
        if (RegOpenKeyExW(HKEY_LOCAL_MACHINE, sub.c_str(), 0, KEY_QUERY_VALUE, &q) != ERROR_SUCCESS) continue;
        for (DWORD i = 0; !mentions; ++i) {
            wchar_t name[256]; DWORD nameLen = 256, type = 0; BYTE data[4096]; DWORD dataLen = sizeof(data);
            LONG rc = RegEnumValueW(q, i, name, &nameLen, nullptr, &type, data, &dataLen);
            if (rc == ERROR_NO_MORE_ITEMS) break;
            if (rc != ERROR_SUCCESS || (type != REG_SZ && type != REG_MULTI_SZ)) continue;
            const wchar_t* w = (const wchar_t*)data; size_t n = dataLen / sizeof(wchar_t);
            std::wstring all(w, n);
            for (auto& ch : all) ch = towupper(ch);
            if (all.find(L"D1B100A1-8888-4444-9999-000000000001") != std::wstring::npos) mentions = true;
        }
        RegCloseKey(q);
        if (!mentions) continue;
        AccessGuard guard; HKEY k = nullptr;
        if (OpenFxForWrite(sub, guard, &k) != ERROR_SUCCESS) { std::wcerr << L"[!] Could not clean " << g << std::endl; continue; }
        std::wcout << L"[i] Cleaning old Diviora entries on other device " << g << std::endl;
        StripDiviora(k, L"");
        RegCloseKey(k);
        guard.Restore();
    }
}

static int Bind(const std::wstring& slot) {
    std::wcout << L"=== Diviora binder (Equalizer APO method, slot ," << slot << L") ===" << std::endl;
    std::wstring guid, name;
    if (!GetDefaultEndpoint(guid, name)) {
        std::wcerr << L"[-] Could not get default render endpoint (is the Windows Audio service running?). No changes made." << std::endl;
        return 1;
    }
    std::wstring sub = FxSubKey(guid);
    const std::wstring efxName = std::wstring(kFxPropsRoot) + L"," + slot;
    const std::wstring efxModes = L"{D3993A3F-99C2-4402-B5EC-A92A0367664B}," + slot;
    static const wchar_t* kDefaultMode = L"{C18E2F7E-933D-4965-B7D1-1EEF228D2AF3}";

    AccessGuard guard;
    HKEY k = nullptr;
    LONG rc = OpenFxForWrite(sub, guard, &k);
    if (rc != ERROR_SUCCESS) {
        std::wcerr << L"[-] Cannot open FxProperties for writing (err=" << rc << L"). No changes made." << std::endl;
        return 1;
    }
    // Same as Equalizer APO 1.4.2: its CLSID goes into one single effect slot
    // (,5 pre-mix SFX, ,6 post-mix MFX or ,7 post-mix EFX; the installer tries them in turn,
    // like Equalizer APO's device test). The composite lists ,13/,14/,15 are left as the
    // driver made them. Diviora is removed from every other slot, so it runs only once.
    StripDiviora(k, efxName);
    LONG r1 = RegSetValueExW(k, efxName.c_str(), 0, REG_SZ, (const BYTE*)kDivioraClsid, (DWORD)((wcslen(kDivioraClsid) + 1) * sizeof(wchar_t)));
    LONG r2 = ERROR_SUCCESS;
    DWORD t = 0, l = 0;
    if (RegQueryValueExW(k, efxModes.c_str(), nullptr, &t, nullptr, &l) != ERROR_SUCCESS) {
        std::vector<wchar_t> m(kDefaultMode, kDefaultMode + wcslen(kDefaultMode));
        m.push_back(L'\0'); m.push_back(L'\0');
        r2 = RegSetValueExW(k, efxModes.c_str(), 0, REG_MULTI_SZ, (const BYTE*)m.data(), (DWORD)(m.size() * sizeof(wchar_t)));
    }
    // Force-enable enhancements exactly like Equalizer APO: delete the "disabled" value.
    LONG r3 = RegDeleteValueW(k, kDisableSysFxName);
    if (r3 == ERROR_FILE_NOT_FOUND) r3 = ERROR_SUCCESS;
    RegCloseKey(k);
    guard.Restore();   // original owner and permissions back
    if (r1 != ERROR_SUCCESS || r2 != ERROR_SUCCESS || r3 != ERROR_SUCCESS) {
        std::wcerr << L"[-] Value write failed (r1=" << r1 << L" r2=" << r2 << L" r3=" << r3 << L")." << std::endl;
        return 1;
    }
    std::wcout << L"[+] Bound (slot ," << slot << L") to: " << name << L" [" << guid << L"]" << std::endl;
    CleanOtherEndpoints(guid);
    std::wcout << L"[+] Original registry permissions restored." << std::endl;
    return 0;
}

int wmain(int argc, wchar_t** argv) {
    if (FAILED(CoInitialize(nullptr))) return 1;
    int rc = 1;
    std::wstring mode = argc > 1 ? argv[1] : L"";
    if (mode == L"--print-guid") {
        std::wstring guid, name;
        if (GetDefaultEndpoint(guid, name)) { std::wcout << guid << std::endl; rc = 0; }
    } else if (mode == L"--dump") {
        std::wstring guid = argc > 2 ? argv[2] : L"", name;
        if (guid.empty() && !GetDefaultEndpoint(guid, name)) std::wcerr << L"[-] No default endpoint." << std::endl;
        else rc = Dump(guid);
    } else if (mode == L"--write" && argc >= 5) {
        rc = WriteOne(argv[2], argv[3], argv[4], argc > 5 ? argv[5] : L"");
    } else if (mode.empty()) {
        rc = Bind(L"7");
    } else if (mode == L"--slot" && argc > 2 && (std::wstring(argv[2]) == L"5" || std::wstring(argv[2]) == L"6" || std::wstring(argv[2]) == L"7")) {
        rc = Bind(argv[2]);
    } else {
        std::wcerr << L"usage: injector_single_slot.exe [--slot 5|6|7 | --print-guid | --dump [guid] | --write <guid> <name> <sz|msz|dword|delete> [data]]" << std::endl;
    }
    CoUninitialize();
    return rc;
}
