// Windows 11 package extension. Keep file work and all UI in the resident GUI.
// The command reuses the same whole-selection COM handoff as the classic verb.
#define UNICODE
#define _UNICODE
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <shlobj.h>
#include <shlwapi.h>
#include <strsafe.h>
#include <new>

namespace {
constexpr CLSID commandId = {0x389db87e, 0x4904, 0x4347, {0x99,0xf1,0x87,0x42,0xa3,0x76,0xf1,0x2b}};
constexpr CLSID serverId = {0x5966bb35, 0x9e5d, 0x44ec, {0x85,0xdd,0x72,0xb8,0x21,0x31,0x9d,0xcc}};
constexpr LPCWSTR verb = L"Software\\Classes\\*\\shell\\CopiaGo.Send";
constexpr LPCWSTR server = L"Software\\Classes\\CLSID\\{5966BB35-9E5D-44EC-85DD-72B821319DCC}\\LocalServer32";
LONG live = 0;
HMODULE module;

bool enabled() {
    // Hide this command if a portable copy owns the verb, or the setting is off.
    WCHAR path[32768], value[32768];
    DWORD length = GetModuleFileNameW(module, path, ARRAYSIZE(path));
    if (!length || length >= ARRAYSIZE(path)) return false;
    WCHAR *leaf = wcsrchr(path, L'\\');
    if (!leaf) return false;
    *leaf = 0;
    DWORD bytes = sizeof(value);
    if (RegGetValueW(HKEY_CURRENT_USER, server, nullptr, RRF_RT_REG_SZ,
                     nullptr, value, &bytes) != ERROR_SUCCESS) return false;
    WCHAR expected[32768];
    return SUCCEEDED(StringCchPrintfW(expected, ARRAYSIZE(expected),
                     L"\"%s\\copiago.exe\" --explorer-server", path))
        && CompareStringOrdinal(value, -1, expected, -1, TRUE) == CSTR_EQUAL;
}

template<class T>
class Object : public T {
    LONG refs = 1;
protected:
    Object() { InterlockedIncrement(&live); }
    virtual ~Object() { InterlockedDecrement(&live); }
public:
    IFACEMETHODIMP QueryInterface(REFIID iid, void **out) override {
        if (!out) return E_POINTER;
        *out = nullptr;
        if (iid != IID_IUnknown && iid != __uuidof(T)) return E_NOINTERFACE;
        *out = static_cast<T*>(this);
        AddRef();
        return S_OK;
    }
    IFACEMETHODIMP_(ULONG) AddRef() override { return InterlockedIncrement(&refs); }
    IFACEMETHODIMP_(ULONG) Release() override {
        LONG left = InterlockedDecrement(&refs);
        if (!left) delete this;
        return left;
    }
};

class Command final : public Object<IExplorerCommand> {
    HRESULT label(LPCWSTR key, PWSTR *out) {
        if (!out) return E_POINTER;
        *out = nullptr;
        WCHAR value[1024];
        DWORD bytes = sizeof(value);
        LONG status = RegGetValueW(HKEY_CURRENT_USER, verb, key, RRF_RT_REG_SZ,
                                  nullptr, value, &bytes);
        return status == ERROR_SUCCESS ? SHStrDupW(value, out) : E_NOTIMPL;
    }
public:
    IFACEMETHODIMP GetTitle(IShellItemArray*, PWSTR *out) override { return label(L"MUIVerb", out); }
    IFACEMETHODIMP GetIcon(IShellItemArray*, PWSTR *out) override { return label(L"Icon", out); }
    IFACEMETHODIMP GetToolTip(IShellItemArray*, PWSTR *out) override {
        *out = nullptr;
        return E_NOTIMPL;
    }
    IFACEMETHODIMP GetCanonicalName(GUID *out) override {
        *out = commandId;
        return S_OK;
    }
    IFACEMETHODIMP GetState(IShellItemArray*, BOOL, EXPCMDSTATE *state) override {
        *state = enabled() ? ECS_ENABLED : ECS_HIDDEN;
        return S_OK;
    }
    IFACEMETHODIMP Invoke(IShellItemArray *items, IBindCtx*) override {
        if (!items || !enabled()) return E_ACCESSDENIED;
        IExecuteCommand *command = nullptr;
        HRESULT result = CoCreateInstance(serverId, nullptr, CLSCTX_LOCAL_SERVER, IID_PPV_ARGS(&command));
        if (FAILED(result)) return result;
        IObjectWithSelection *selection = nullptr;
        result = command->QueryInterface(IID_PPV_ARGS(&selection));
        if (SUCCEEDED(result)) {
            result = selection->SetSelection(items);
            selection->Release();
            if (SUCCEEDED(result)) result = command->Execute();
        }
        command->Release();
        return result;
    }
    IFACEMETHODIMP GetFlags(EXPCMDFLAGS *out) override {
        *out = ECF_DEFAULT;
        return S_OK;
    }
    IFACEMETHODIMP EnumSubCommands(IEnumExplorerCommand **out) override {
        *out = nullptr;
        return E_NOTIMPL;
    }
};

template<class T> HRESULT create(REFIID iid, void **out) {
    T *object = new(std::nothrow) T();
    if (!object) return E_OUTOFMEMORY;
    HRESULT hr = object->QueryInterface(iid, out);
    object->Release();
    return hr;
}

class Factory final : public Object<IClassFactory> {
public:
    IFACEMETHODIMP CreateInstance(IUnknown *outer, REFIID iid, void **out) override {
        return outer ? CLASS_E_NOAGGREGATION : create<Command>(iid, out);
    }
    IFACEMETHODIMP LockServer(BOOL lock) override {
        if (lock) InterlockedIncrement(&live); else InterlockedDecrement(&live);
        return S_OK;
    }
};
}

BOOL WINAPI DllMain(HMODULE handle, DWORD reason, void*) {
    if (reason == DLL_PROCESS_ATTACH) module = handle;
    return TRUE;
}
// Match the SDK declarations. The module definition exports both COM entry points.
STDAPI DllGetClassObject(REFCLSID clsid, REFIID iid, void **out) {
    return clsid == commandId ? create<Factory>(iid, out) : CLASS_E_CLASSNOTAVAILABLE;
}
STDAPI DllCanUnloadNow(void) {
    return InterlockedCompareExchange(&live, 0, 0) == 0 ? S_OK : S_FALSE;
}
