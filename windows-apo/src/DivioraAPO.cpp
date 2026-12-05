#include "DivioraAPO.h"
#include "ConfigManager.h"
#include "DebugLog.h"
#include <cstring>

// "Switch to pass-through" marker for the engine hand-off (dvr_engine_create returns
// NULL for an empty/disabled config, and NULL already means "nothing pending").
static DvrEngine* const kBypassEngine = reinterpret_cast<DvrEngine*>(static_cast<uintptr_t>(1));

static void FreeEngine(DvrEngine* e) {
    if (e && e != kBypassEngine) dvr_engine_destroy(e);
}

// PKEY_Device_FriendlyName {a45c254e-df1c-4efd-8020-67d146a850e0},14 (defined here to
// avoid needing INITGUID for functiondiscoverykeys_devpkey.h).
static const PROPERTYKEY kPkeyDeviceFriendlyName =
    { { 0xa45c254e, 0xdf1c, 0x4efd, { 0x80, 0x20, 0x67, 0xd1, 0x46, 0xa8, 0x50, 0xe0 } }, 14 };
// PKEY_AudioEndpoint_GUID {1da5d803-d492-4edd-8c23-e0c0ffee7f0e},4: the endpoint's GUID, which
// Equalizer APO's "Device:" lines usually contain.
static const PROPERTYKEY kPkeyAudioEndpointGuid =
    { { 0x1da5d803, 0xd492, 0x4edd, { 0x8c, 0x23, 0xe0, 0xc0, 0xff, 0xee, 0x7f, 0x0e } }, 4 };

// KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {00000003-0000-0010-8000-00aa00389b71}
static const GUID kSubtypeIeeeFloat =
    { 0x00000003, 0x0000, 0x0010, { 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71 } };

DivioraAPO::DivioraAPO(IUnknown* pUnkOuter)
    : m_pUnkOuter(nullptr), m_cRef(1), m_registered(false), m_locked(false), m_formatIsFloat32(false),
      m_loggedFirstProcess(false), m_sampleRate(48000), m_channels(2), m_bytesPerFrame(8), m_pending(nullptr), m_active(nullptr), m_retired(nullptr) {
    m_inner.self = this;
    // Not aggregated: the inner unknown is also the controlling unknown.
    m_pUnkOuter = pUnkOuter ? pUnkOuter : static_cast<IUnknown*>(&m_inner);
}

DivioraAPO::~DivioraAPO() {
    DvrLog(L"Destroyed this=%p registered=%d locked=%d", this, m_registered ? 1 : 0, m_locked ? 1 : 0);
    if (m_registered) {
        ConfigManager::Instance().Unregister(this);
        std::lock_guard<std::mutex> g(ConfigManager::Instance().Mutex());
        if (m_locked) { m_locked = false; DivioraStats().locked--; }
    }
    FreeAllEngines();
}

// ---------------- IUnknown (COM aggregation) ----------------
// Windows audio (audiodg.exe) creates APOs aggregated: CreateInstance(pUnkOuter, IID_IUnknown).
// Per the COM rules the inner unknown answers QueryInterface and owns the lifetime, and
// every interface's IUnknown methods delegate to the outer (controlling) object.
HRESULT DivioraAPO::NonDelegatingQueryInterface(REFIID riid, void** ppv) {
    if (!ppv) return E_POINTER;
    if (riid == __uuidof(IUnknown))
        *ppv = static_cast<IUnknown*>(&m_inner);
    else if (riid == __uuidof(IAudioProcessingObject))
        *ppv = static_cast<IAudioProcessingObject*>(this);
    else if (riid == __uuidof(IAudioProcessingObjectConfiguration))
        *ppv = static_cast<IAudioProcessingObjectConfiguration*>(this);
    else if (riid == __uuidof(IAudioProcessingObjectRT))
        *ppv = static_cast<IAudioProcessingObjectRT*>(this);
    else if (riid == __uuidof(IAudioSystemEffects))
        *ppv = static_cast<IAudioSystemEffects*>(this);
    // IAudioSystemEffects2 is deliberately NOT offered (like Equalizer APO): Windows then asks
    // an effect which effects it runs, and newer Windows 11 builds drop APOs that answer
    // "none" from the stream before any audio passes.
    else {
        static std::atomic<int> logged{0};
        if (logged.fetch_add(1) < 40) DvrLog(L"APO::QueryInterface not offered %s", DvrGuidStr(riid).s);
        *ppv = nullptr;
        return E_NOINTERFACE;
    }
    static_cast<IUnknown*>(*ppv)->AddRef();
    return S_OK;
}
STDMETHODIMP DivioraAPO::QueryInterface(REFIID riid, void** ppv) { return m_pUnkOuter->QueryInterface(riid, ppv); }
STDMETHODIMP_(ULONG) DivioraAPO::AddRef() { return m_pUnkOuter->AddRef(); }
STDMETHODIMP_(ULONG) DivioraAPO::Release() { return m_pUnkOuter->Release(); }

// ---------------- IAudioProcessingObject ----------------
STDMETHODIMP DivioraAPO::Reset() { DvrLog(L"Reset this=%p", this); return S_OK; }

STDMETHODIMP DivioraAPO::GetLatency(HNSTIME* pTime) {
    if (!pTime) return E_POINTER;
    *pTime = 0;
    return S_OK;
}

STDMETHODIMP DivioraAPO::GetRegistrationProperties(APO_REG_PROPERTIES** ppRegProps) {
    if (!ppRegProps) return E_POINTER;
    auto* p = static_cast<APO_REG_PROPERTIES*>(CoTaskMemAlloc(sizeof(APO_REG_PROPERTIES)));
    if (!p) return E_OUTOFMEMORY;
    ZeroMemory(p, sizeof(*p));
    p->clsid = CLSID_DivioraAPO;
    p->Flags = static_cast<APO_FLAG>(APO_FLAG_INPLACE | APO_FLAG_SAMPLESPERFRAME_MUST_MATCH |
                                     APO_FLAG_FRAMESPERSECOND_MUST_MATCH | APO_FLAG_BITSPERSAMPLE_MUST_MATCH);
    wcscpy_s(p->szFriendlyName, L"Diviora Endpoint APO");
    wcscpy_s(p->szCopyrightInfo, L"Diviora");
    p->u32MajorVersion = 1;
    p->u32MinorVersion = 1;
    p->u32MinInputConnections = 1;
    p->u32MaxInputConnections = 1;
    p->u32MinOutputConnections = 1;
    p->u32MaxOutputConnections = 1;
    p->u32MaxInstances = 0xFFFFFFFF; // one SFX instance per stream; never refuse a stream
    p->u32NumAPOInterfaces = 1;
    p->iidAPOInterfaceList[0] = __uuidof(IAudioProcessingObject);
    *ppRegProps = p;
    return S_OK;
}

STDMETHODIMP DivioraAPO::Initialize(UINT32 cbDataSize, BYTE* pbyData) {
    bool discoveryOnly = false;
    if (pbyData && cbDataSize >= sizeof(APOInitSystemEffects)) {
        auto* base = reinterpret_cast<APOInitBaseStruct*>(pbyData);
        auto* init = reinterpret_cast<APOInitSystemEffects*>(pbyData);
        if (base->cbSize == sizeof(APOInitSystemEffects2) && cbDataSize >= sizeof(APOInitSystemEffects2)) {
            discoveryOnly = reinterpret_cast<APOInitSystemEffects2*>(pbyData)->InitializeForDiscoveryOnly != FALSE;
        }
        // Endpoint name, so "Device:" blocks in the config apply to the right output.
        if (init->pAPOEndpointProperties) {
            PROPVARIANT v;
            PropVariantInit(&v);
            if (SUCCEEDED(init->pAPOEndpointProperties->GetValue(kPkeyDeviceFriendlyName, &v)) &&
                v.vt == VT_LPWSTR && v.pwszVal) {
                m_deviceName = v.pwszVal;
            }
            PropVariantClear(&v);
            PropVariantInit(&v);
            if (SUCCEEDED(init->pAPOEndpointProperties->GetValue(kPkeyAudioEndpointGuid, &v)) &&
                v.vt == VT_LPWSTR && v.pwszVal) {
                // "Speakers (Realtek(R) Audio) {guid}": name and GUID, like Equalizer APO matches.
                m_deviceName += L" ";
                m_deviceName += v.pwszVal;
            }
            PropVariantClear(&v);
        }
    }
    DvrLog(L"Initialize this=%p cbDataSize=%u cbSize=%u discoveryOnly=%d device='%s'",
           this, cbDataSize, (pbyData && cbDataSize >= sizeof(APOInitBaseStruct)) ? reinterpret_cast<APOInitBaseStruct*>(pbyData)->cbSize : 0,
           discoveryOnly ? 1 : 0, m_deviceName.c_str());
    if (!discoveryOnly && !m_registered) {
        ConfigManager::Instance().Register(this);
        m_registered = true;
    }
    return S_OK;
}

STDMETHODIMP DivioraAPO::IsInputFormatSupported(IAudioMediaType* pOpposite, IAudioMediaType* pRequested,
                                                IAudioMediaType** ppSupported) {
    UNREFERENCED_PARAMETER(pOpposite);
    static std::atomic<int> logged{0};
    if (logged.fetch_add(1) < 40) {
        const WAVEFORMATEX* w = pRequested ? pRequested->GetAudioFormat() : nullptr;
        DvrLog(L"IsFormatSupported this=%p tag=0x%x ch=%u rate=%u bits=%u",
               this, w ? w->wFormatTag : 0, w ? w->nChannels : 0, w ? w->nSamplesPerSec : 0, w ? w->wBitsPerSample : 0);
    }
    if (!pRequested || !ppSupported) return E_POINTER;
    // In-place pass-through of whatever the engine negotiates; non-float formats are
    // passed through untouched (see LockForProcess).
    *ppSupported = pRequested;
    pRequested->AddRef();
    return S_OK;
}

STDMETHODIMP DivioraAPO::IsOutputFormatSupported(IAudioMediaType* pOpposite, IAudioMediaType* pRequested,
                                                 IAudioMediaType** ppSupported) {
    return IsInputFormatSupported(pOpposite, pRequested, ppSupported);
}

STDMETHODIMP DivioraAPO::GetInputChannelCount(UINT32* pu32ChannelCount) {
    if (!pu32ChannelCount) return E_POINTER;
    *pu32ChannelCount = m_channels;
    return S_OK;
}

// ---------------- IAudioProcessingObjectConfiguration ----------------
STDMETHODIMP DivioraAPO::LockForProcess(UINT32 numIn, APO_CONNECTION_DESCRIPTOR** ppIn,
                                        UINT32 numOut, APO_CONNECTION_DESCRIPTOR** ppOut) {
    if (numIn != 1 || numOut != 1) return APOERR_NUM_CONNECTIONS_INVALID;
    if (!ppIn || !ppIn[0] || !ppOut || !ppOut[0]) return E_POINTER;
    if (m_locked) return APOERR_APO_LOCKED;

    bool isFloat = false;
    UINT32 rate = 48000, channels = 2, blockAlign = 8;
    if (ppIn[0]->pFormat) {
        const WAVEFORMATEX* wfx = ppIn[0]->pFormat->GetAudioFormat();
        if (wfx) {
            rate = wfx->nSamplesPerSec;
            channels = wfx->nChannels;
            blockAlign = wfx->nBlockAlign;
            if (wfx->wBitsPerSample == 32) {
                if (wfx->wFormatTag == WAVE_FORMAT_IEEE_FLOAT) isFloat = true;
                else if (wfx->wFormatTag == WAVE_FORMAT_EXTENSIBLE && wfx->cbSize >= 22) {
                    const auto* ext = reinterpret_cast<const WAVEFORMATEXTENSIBLE*>(wfx);
                    isFloat = IsEqualGUID(ext->SubFormat, kSubtypeIeeeFloat) != FALSE;
                }
            }
        }
    }

    auto& mgr = ConfigManager::Instance();
    std::lock_guard<std::mutex> g(mgr.Mutex());
    FreeAllEngines();
    m_sampleRate = rate;
    m_channels = channels;
    m_bytesPerFrame = blockAlign;
    m_formatIsFloat32 = isFloat && channels >= 1 && channels <= 8;
    m_locked = true;
    // Not processing yet, so the active engine can be set directly.
    m_active = m_formatIsFloat32 ? Compile(mgr.CurrentText()) : nullptr;

    auto& st = DivioraStats();
    st.locked++;
    st.last_sample_rate = static_cast<LONG>(rate);
    st.last_channels = static_cast<LONG>(channels);
    if (!m_formatIsFloat32) st.non_float_streams++;
    DvrLog(L"LockForProcess this=%p rate=%u ch=%u blockAlign=%u float32=%d engine=%s",
           this, rate, channels, blockAlign, m_formatIsFloat32 ? 1 : 0,
           m_active && m_active != kBypassEngine ? L"filters" : L"pass-through");
    return S_OK;
}

STDMETHODIMP DivioraAPO::UnlockForProcess() {
    std::lock_guard<std::mutex> g(ConfigManager::Instance().Mutex());
    if (!m_locked) return APOERR_ALREADY_UNLOCKED;
    m_locked = false;
    FreeAllEngines();
    DivioraStats().locked--;
    DvrLog(L"UnlockForProcess this=%p", this);
    return S_OK;
}

// ---------------- IAudioProcessingObjectRT (audio thread) ----------------
// No allocation, locking, file access or COM calls in here.
STDMETHODIMP_(void) DivioraAPO::APOProcess(UINT32 numIn, APO_CONNECTION_PROPERTY** ppIn,
                                           UINT32 numOut, APO_CONNECTION_PROPERTY** ppOut) {
    auto& st = DivioraStats();
    st.process_calls.fetch_add(1, std::memory_order_relaxed);
    if (numIn == 0 || numOut == 0 || !ppIn || !ppOut || !ppIn[0] || !ppOut[0]) return;

    const UINT32 frames = ppIn[0]->u32ValidFrameCount;
    auto* in = reinterpret_cast<float*>(ppIn[0]->pBuffer);
    auto* out = reinterpret_cast<float*>(ppOut[0]->pBuffer);
    if (!in || !out) return;
    if (!m_loggedFirstProcess) {
        m_loggedFirstProcess = true;   // one message per instance, not per buffer
        DvrLog(L"APOProcess first buffer this=%p frames=%u flags=%u inplace=%d", this, frames,
               (unsigned)ppIn[0]->u32BufferFlags, in == out ? 1 : 0);
    }

    if (ppIn[0]->u32BufferFlags == BUFFER_SILENT) {
        if (out != in) ZeroMemory(out, static_cast<size_t>(frames) * m_bytesPerFrame);
        ppOut[0]->u32ValidFrameCount = frames;
        ppOut[0]->u32BufferFlags = BUFFER_SILENT;
        return;
    }
    if (out != in) {
        // Not expected (APO_FLAG_INPLACE), but keep audio flowing if it happens.
        memcpy(out, in, static_cast<size_t>(frames) * m_bytesPerFrame);
    }

    if (m_formatIsFloat32) {
        // Take a newly compiled engine, if any, unless the previous one is still waiting
        // to be freed by the control thread.
        if (m_retired.load(std::memory_order_acquire) == nullptr) {
            DvrEngine* next = m_pending.exchange(nullptr, std::memory_order_acq_rel);
            if (next) {
                m_retired.store(m_active, std::memory_order_release);
                m_active = next;
            }
        }
        if (m_active && m_active != kBypassEngine) {
            dvr_engine_process(m_active, out, frames, m_channels);
            st.filtered_frames.fetch_add(frames, std::memory_order_relaxed);
        }
#ifdef DIVIORA_CANARY
        // Diagnostic build only: always -12 dB, to hear whether audio passes through Diviora.
        for (size_t i = 0, n = static_cast<size_t>(frames) * m_channels; i < n; ++i) out[i] *= 0.25f;
#endif
    }
    st.processed_frames.fetch_add(frames, std::memory_order_relaxed);
    ppOut[0]->u32ValidFrameCount = frames;
    ppOut[0]->u32BufferFlags = BUFFER_VALID;
}

STDMETHODIMP_(UINT32) DivioraAPO::CalcInputFrames(UINT32 outFrames) { return outFrames; }
STDMETHODIMP_(UINT32) DivioraAPO::CalcOutputFrames(UINT32 inFrames) { return inFrames; }

// ---------------- IAudioSystemEffects2 ----------------
STDMETHODIMP DivioraAPO::GetEffectsList(LPGUID* ppEffectsIds, UINT* pcEffects, HANDLE Event) {
    UNREFERENCED_PARAMETER(Event);
    if (!ppEffectsIds || !pcEffects) return E_POINTER;
    DvrLog(L"GetEffectsList this=%p", this);
    // Never report "no effects": report this APO itself as one active effect.
    auto* ids = static_cast<LPGUID>(CoTaskMemAlloc(sizeof(GUID)));
    if (!ids) return E_OUTOFMEMORY;
    ids[0] = CLSID_DivioraAPO;
    *ppEffectsIds = ids;
    *pcEffects = 1;
    return S_OK;
}

// ---------------- Config hand-off (control thread, ConfigManager mutex held) ----------------
DvrEngine* DivioraAPO::Compile(const std::string& text) const {
    if (text.empty()) return kBypassEngine;
    uint32_t stages = 0, warnings = 0;
    DvrEngine* e = dvr_engine_create(reinterpret_cast<const uint8_t*>(text.data()), text.size(),
                                     m_deviceName.empty() ? nullptr : reinterpret_cast<const uint16_t*>(m_deviceName.c_str()),
                                     m_sampleRate, m_channels, &stages, &warnings);
    auto& st = DivioraStats();
    st.active_stages = e ? static_cast<LONG>(stages) : 0;
    st.config_warnings = static_cast<LONG>(warnings);
    { std::lock_guard<std::mutex> g(st.device_mutex); st.last_device = m_deviceName; }
    DvrLog(L"Compile: device='%s' rate=%u ch=%u stages=%u warnings=%u", m_deviceName.c_str(), m_sampleRate, m_channels, stages, warnings);
    return e ? e : kBypassEngine;
}

void DivioraAPO::OnConfigChanged(const std::string& text) {
    if (!m_locked || !m_formatIsFloat32) return;
    DvrEngine* old = m_pending.exchange(Compile(text), std::memory_order_acq_rel);
    FreeEngine(old); // superseded before the audio thread picked it up
}

void DivioraAPO::ReleaseRetired() {
    FreeEngine(m_retired.exchange(nullptr, std::memory_order_acq_rel));
}

void DivioraAPO::FreeAllEngines() {
    FreeEngine(m_pending.exchange(nullptr));
    FreeEngine(m_retired.exchange(nullptr));
    FreeEngine(m_active);
    m_active = nullptr;
}
