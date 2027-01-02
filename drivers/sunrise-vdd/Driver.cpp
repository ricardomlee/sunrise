// WDK glue for one private output. Live IOCTLs are exclusive to a file
// object. Only complete, bounded compressed pictures leave the worker.
#define NOMINMAX
// Use the WDK's NTSTATUS definitions exactly once.
#define WIN32_NO_STATUS
#include <windows.h>
#undef WIN32_NO_STATUS
#include <ntstatus.h>
#include <bugcodes.h>
#include <wudfwdm.h>
#include <wdf.h>
#include <iddcx.h>

extern "C" UINT sunrise_mode(UINT, UINT*);
extern "C" void* sunrise_worker_open(UINT, LONG, IDXGIDevice**);
#ifdef SUNRISE_BENCH
extern "C" int sunrise_worker_frame(void*, UINT, IDXGIResource*, UINT, UINT, BYTE*, UINT);
#endif
extern "C" void sunrise_worker_close(void*);
extern "C" const void* sunrise_worker_bridge(void*);
extern "C" void sunrise_live_cancel(const void*);
extern "C" UINT sunrise_live_io(const void*,const UINT*,BYTE*,UINT);
extern "C" int sunrise_live_frame(void*,IDXGIResource*,UINT,UINT,UINT);
extern "C" DRIVER_INITIALIZE DriverEntry;

namespace {
constexpr GUID InterfaceId = {0x7478a052,0x35f7,0x4d35,{0x85,0xf4,0x7d,0x4c,0x7b,0x70,0x63,0x51}};
constexpr ULONG Query = CTL_CODE(FILE_DEVICE_UNKNOWN,0x800,METHOD_BUFFERED,FILE_READ_ACCESS);
// A separate read-only query confirms support before a temporary modeset.
constexpr ULONG Modes = CTL_CODE(FILE_DEVICE_UNKNOWN,0x804,METHOD_BUFFERED,FILE_READ_ACCESS);
// Capability probe only. The returned identity is the ordinary status
// record. Success indicates support for codec-tagged live requests.
constexpr ULONG Codecs = CTL_CODE(FILE_DEVICE_UNKNOWN,0x805,METHOD_BUFFERED,FILE_READ_ACCESS);
// Same fixed-size status reply. Only this revision accepts a sampling rate.
constexpr ULONG Pacing = CTL_CODE(FILE_DEVICE_UNKNOWN,0x806,METHOD_BUFFERED,FILE_READ_ACCESS);
#ifdef SUNRISE_BENCH
constexpr ULONG Arm = CTL_CODE(FILE_DEVICE_UNKNOWN,0x801,METHOD_BUFFERED,FILE_READ_ACCESS|FILE_WRITE_ACCESS);
#endif
constexpr ULONG Live = CTL_CODE(FILE_DEVICE_UNKNOWN,0x802,METHOD_BUFFERED,FILE_READ_ACCESS|FILE_WRITE_ACCESS);
// Opt-in, fixed-size prefix of five QPC samples. The original Live ABI
// stays synchronous and non-waiting for older hosts.
constexpr ULONG LiveWait = CTL_CODE(FILE_DEVICE_UNKNOWN,0x803,METHOD_BUFFERED,FILE_READ_ACCESS|FILE_WRITE_ACCESS);
struct Timing {
    LARGE_INTEGER entered, locked, sleep, resumed, completed;
};
static_assert(sizeof(Timing)==40);
constexpr UINT MaxReply = 32+256*1024;
enum Phase : UINT { Offline, Ready, Armed, Running, Complete, Failed, Streaming };
struct Reply {
    UINT version;
    Phase phase;
    LUID adapter;
    UINT target, generation, length;
    HRESULT error;
    BYTE json[4096];
};
static_assert(sizeof(Reply)==4128);
// On a modeset, dropping the last DXGI device can unload the GPU runtime
// just before the next Assign creates its device. Keep a COM reference for
// that handoff only. The next worker ALWAYS creates a new device, bridge,
// textures and encoder. No old device is handed to IddCx or used for I/O.
// WDF zeroes the context. stop() joins the old thread before another run()
// or cleanup, and clear() joins the only callback that touches the pointer.
struct DeviceHandoff {
    PTP_TIMER timer;
    LUID adapter;
    IUnknown* reference;

    void release() {
        if (reference) {
            reference->Release();
            reference=nullptr;
        }
    }
    static void CALLBACK expire(PTP_CALLBACK_INSTANCE,void* ctx,PTP_TIMER) {
        static_cast<DeviceHandoff*>(ctx)->release();
    }
    void clear() {
        if (!timer) return;
        SetThreadpoolTimer(timer,nullptr,0,0);
        WaitForThreadpoolTimerCallbacks(timer,TRUE);
        CloseThreadpoolTimer(timer);
        timer=nullptr;
        release();
    }
    void beforeOpen(LUID next) {
        if (next.LowPart!=adapter.LowPart || next.HighPart!=adapter.HighPart)
            clear();
    }
    void retain(LUID current,IUnknown* device) {
        timer=CreateThreadpoolTimer(expire,this,nullptr);
        if (!timer) return; // Cold start remains fully supported.
        adapter=current;
        device->AddRef();
        reference=device;
        LARGE_INTEGER delay{};
        delay.QuadPart=-750LL*10000; // relative, in 100 ns units
        FILETIME due{delay.LowPart,static_cast<DWORD>(delay.HighPart)};
        SetThreadpoolTimer(timer,&due,0,0);
    }
};
struct Device {
    SRWLOCK lock;  // WDF zero-initializes contexts.
    CONDITION_VARIABLE published;
    bool waiting;
    Reply reply;
    bool arrived;
    bool assigned;
    HANDLE thread, stop;
    IDARG_IN_SETSWAPCHAIN chain;
    IDDCX_ADAPTER adapter;
    const void* bridge;
    WDFFILEOBJECT owner;
    ULONGLONG lastRead;
    DeviceHandoff handoff;
};
struct Parent { Device* device; };
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(Device, context);
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(Parent, parent);

// All access to owner and the borrowed bridge pointer is under lock.
void cancelLive(Device* d) {
    if (!d->owner) return;
    sunrise_live_cancel(d->bridge);
    d->owner=nullptr;
    WakeAllConditionVariable(&d->published);
    d->reply.phase=Ready;
    d->reply.length=0;
}
void fileCleanup(WDFFILEOBJECT file) {
    auto d=context(WdfFileObjectGetDevice(file));
    AcquireSRWLockExclusive(&d->lock);
    if (d->owner==file) cancelLive(d);
    ReleaseSRWLockExclusive(&d->lock);
}

void offline(Device* d,HRESULT hr) {
    AcquireSRWLockExclusive(&d->lock);
    cancelLive(d);
    d->bridge=nullptr;
    d->assigned=false;
    d->reply.phase=Offline;
    d->reply.error=hr;
    d->reply.length=0;
    ReleaseSRWLockExclusive(&d->lock);
}

// Always drain the compositor even when no benchmark is active. The Rust
// side borrows one reference. It cannot queue an encode across a release.
HRESULT pump(Device* d,void* worker) {
    const auto& chain=d->chain;
    const HANDLE events[]={d->stop,chain.hNextSurfaceAvailable};
    bool wasLive=false;
#ifdef SUNRISE_BENCH
    bool active=false;
#endif
#ifdef SUNRISE_BENCH
    BYTE text[4096]{};
#endif
    while (WaitForSingleObject(d->stop,0)==WAIT_TIMEOUT) {
        AcquireSRWLockExclusive(&d->lock);
        if (d->owner && GetTickCount64()-d->lastRead>2000) cancelLive(d);
        const bool live=d->owner!=nullptr;
        const auto generation=d->reply.generation;
#ifdef SUNRISE_BENCH
        bool begin=d->reply.phase==Armed;
        if (begin) { d->reply.phase=Running; active=true; }
#endif
        ReleaseSRWLockExclusive(&d->lock);
        IDARG_OUT_RELEASEANDACQUIREBUFFER next{};
        HRESULT hr=IddCxSwapChainReleaseAndAcquireBuffer(chain.hSwapChain,&next);
        bool pending=hr==E_PENDING;
        if (FAILED(hr) && !pending) return hr;
        const auto& frame=next.MetaData;
        if (!pending && !frame.pSurface) {
            (void)IddCxSwapChainFinishedProcessingFrame(chain.hSwapChain);
            return E_UNEXPECTED;
        }
#ifdef SUNRISE_BENCH
        int written=0;
#endif
        int liveResult=0;
        if (live || wasLive) {
            liveResult=sunrise_live_frame(worker,live && !pending?frame.pSurface:nullptr,
                frame.PresentationFrameNumber,live && frame.HwProtectedSurface!=FALSE,generation);
            if (liveResult>0) {
                // Serialize with the reader's empty check and atomic unlock.
                // Never hold the device lock over a GPU or IddCx call.
                AcquireSRWLockExclusive(&d->lock);
                if (d->waiting) WakeConditionVariable(&d->published);
                ReleaseSRWLockExclusive(&d->lock);
            }
        }
        wasLive=live;
#ifdef SUNRISE_BENCH
        if (active) {
            written=sunrise_worker_frame(worker,begin,pending?nullptr:frame.pSurface,
                frame.PresentationFrameNumber,frame.HwProtectedSurface!=FALSE,text,sizeof(text));
        }
#endif
        if (!pending) {
            frame.pSurface->Release();
            hr=IddCxSwapChainFinishedProcessingFrame(chain.hSwapChain);
            if (FAILED(hr)) return hr;
        }
        if (liveResult<0) {
            AcquireSRWLockExclusive(&d->lock);
            if (d->reply.generation==generation) cancelLive(d);
            ReleaseSRWLockExclusive(&d->lock);
        }
#ifdef SUNRISE_BENCH
        if (written!=0) {
            if (written>4096 || written< -4096) return E_UNEXPECTED;
            active=false;
            AcquireSRWLockExclusive(&d->lock);
            auto& r=d->reply;
            r.length=static_cast<UINT>(written<0?-written:written);
            CopyMemory(r.json,text,r.length);
            r.phase=written>0?Complete:Failed;
            ReleaseSRWLockExclusive(&d->lock);
        }
#endif
        if (pending) {
            DWORD status=WaitForMultipleObjects(2,events,FALSE,live?8:50);
            if (status==WAIT_FAILED) return HRESULT_FROM_WIN32(GetLastError());
            if (status==WAIT_OBJECT_0) break;
        }
    }
    return S_OK;
}
DWORD WINAPI run(void* opaque) {
    Device* d=static_cast<Device*>(opaque);
    const auto chain=d->chain;
    IDARG_IN_SWAPCHAINSETDEVICE binding{};
    d->handoff.beforeOpen(chain.RenderAdapterLuid);
    void* worker=sunrise_worker_open(chain.RenderAdapterLuid.LowPart,chain.RenderAdapterLuid.HighPart,&binding.pDevice);
    d->handoff.clear();
    HRESULT hr=worker?IddCxSwapChainSetDevice(chain.hSwapChain,&binding):DXGI_ERROR_UNSUPPORTED;
    if (SUCCEEDED(hr)) {
        AcquireSRWLockExclusive(&d->lock);
        d->assigned=true;
        d->bridge=sunrise_worker_bridge(worker);
        d->reply.phase=Ready;
        d->reply.error=S_OK;
        d->reply.length=0;
        ++d->reply.generation;
        ReleaseSRWLockExclusive(&d->lock);
        hr=pump(d,worker);
        if (hr==S_OK || hr==DXGI_ERROR_ACCESS_LOST)
            d->handoff.retain(chain.RenderAdapterLuid,binding.pDevice);
    }
    offline(d,hr);
    if (worker) sunrise_worker_close(worker);
    WdfObjectDelete(reinterpret_cast<WDFOBJECT>(chain.hSwapChain));
    return 0;
}

void stop(Device* d) {
    if (d->thread) {
        SetEvent(d->stop);
        WaitForSingleObject(d->thread,INFINITE);
        CloseHandle(d->thread);
        d->thread=nullptr;
    }
    if (d->stop) { CloseHandle(d->stop); d->stop=nullptr; }
}
NTSTATUS assign(IDDCX_MONITOR monitor,const IDARG_IN_SETSWAPCHAIN* in) {
    auto d=parent(monitor)->device;
    stop(d);
    d->chain=*in;
    d->stop=CreateEventW(nullptr,TRUE,FALSE,nullptr);
    if (d->stop) d->thread=CreateThread(nullptr,0,run,d,0,nullptr);
    if (!d->thread) {
        stop(d);
        return STATUS_GRAPHICS_INDIRECT_DISPLAY_ABANDON_SWAPCHAIN;
    }
    return STATUS_SUCCESS;
}
NTSTATUS unassign(IDDCX_MONITOR monitor) {
    stop(parent(monitor)->device);
    return STATUS_SUCCESS;
}
void cleanup(WDFOBJECT obj) {
    auto d=context(obj);
    stop(d);
    d->handoff.clear();
}

void liveIo(Device* d,WDFREQUEST request,size_t outSize,size_t inSize,bool timed) {
    Timing timing{};
    if (timed) QueryPerformanceCounter(&timing.entered);
    const size_t prefix=timed?sizeof(Timing):0;
    UINT args[5]{}; // action, generation, fps, bitrate, sampling Hz + codec + refresh
    WDFFILEOBJECT file=WdfRequestGetFileObject(request);
    if (!file || inSize!=sizeof(args) || outSize!=MaxReply+prefix) {
        WdfRequestComplete(request,STATUS_INVALID_PARAMETER);
        return;
    }
    void* buffer=nullptr;
    auto s=WdfRequestRetrieveInputBuffer(request,sizeof(args),&buffer,nullptr);
    if (!NT_SUCCESS(s)) { WdfRequestComplete(request,s); return; }
    CopyMemory(args,buffer,sizeof(args));
    s=WdfRequestRetrieveOutputBuffer(request,outSize,&buffer,nullptr);
    if (!NT_SUCCESS(s)) { WdfRequestComplete(request,s); return; }
    auto out=static_cast<BYTE*>(buffer)+prefix;
    UINT n=0;
    AcquireSRWLockExclusive(&d->lock);
    if (timed) {
        QueryPerformanceCounter(&timing.locked);
        timing.sleep=timing.resumed=timing.locked;
    }
    auto& r=d->reply;
    const bool start=args[0]==1;
    if (!d->arrived || !d->assigned || !d->bridge) s=STATUS_DEVICE_NOT_READY;
    else if (d->waiting && args[0]!=3) s=STATUS_DEVICE_BUSY;
    else if (start ? (d->owner ||
#ifdef SUNRISE_BENCH
                       r.phase==Running || r.phase==Armed ||
#endif
                       args[1]!=r.generation+1)
                    : (d->owner!=file || args[1]!=r.generation)) s=STATUS_DEVICE_BUSY;
    else {
        n=sunrise_live_io(d->bridge,args,out,MaxReply);
        if (timed && args[0]==2 && n==32) {
            // Do not retain the borrowed Rust bridge across a wait. A timeout
            // or spurious wake returns an ordinary empty reply if still idle.
            d->waiting=true;
            QueryPerformanceCounter(&timing.sleep);
            const BOOL signaled=SleepConditionVariableSRW(&d->published,&d->lock,12,0);
            const bool failed=!signaled && GetLastError()!=ERROR_TIMEOUT;
            QueryPerformanceCounter(&timing.resumed);
            d->waiting=false;
            if (failed || !d->arrived || !d->assigned || !d->bridge ||
                d->owner!=file || r.generation!=args[1]) {
                ReleaseSRWLockExclusive(&d->lock);
                WdfRequestComplete(request,STATUS_DEVICE_NOT_READY);
                return;
            }
            args[4]&=~1u; // Consume refresh once, preserve codec across the wait.
            n=sunrise_live_io(d->bridge,args,out,MaxReply);
        }
        if (n<32 || n>MaxReply) { s=STATUS_INVALID_PARAMETER; n=0; }
        else {
            d->lastRead=GetTickCount64();
            if (start) {
                ++r.generation;
                r.length=0;
                r.phase=Streaming;
                d->owner=file;
            } else if (args[0]==3) cancelLive(d);
        }
    }
    ReleaseSRWLockExclusive(&d->lock);
    if (timed && NT_SUCCESS(s)) {
        QueryPerformanceCounter(&timing.completed);
        CopyMemory(buffer,&timing,sizeof(timing));
        n+=sizeof(Timing);
    }
    WdfRequestCompleteWithInformation(request,s,n);
}

// Versioned, fixed-size requests. No user pointers, external texture handles
// or arbitrary output paths are accepted. Return only header and used bytes.
void ioctl(WDFDEVICE device,WDFREQUEST request,size_t outSize,size_t inSize,ULONG op) {
    if (op==Live || op==LiveWait) { liveIo(context(device),request,outSize,inSize,op==LiveWait); return; }
    if ((op!=Query && op!=Modes && op!=Codecs && op!=Pacing
#ifdef SUNRISE_BENCH
         && op!=Arm
#endif
        ) || inSize!=0 || outSize!=sizeof(Reply)) {
        WdfRequestComplete(request,STATUS_INVALID_DEVICE_REQUEST);
        return;
    }
    void* buffer=nullptr;
    NTSTATUS s=WdfRequestRetrieveOutputBuffer(request,sizeof(Reply),&buffer,nullptr);
    if (!NT_SUCCESS(s)) { WdfRequestComplete(request,s); return; }
    auto d=context(device);
    size_t bytes=0;
    AcquireSRWLockExclusive(&d->lock);
    Reply& r=d->reply;
#ifdef SUNRISE_BENCH
    if (op==Arm) {
        if (!d->arrived || !d->assigned || d->owner || r.phase==Running || r.phase==Armed) s=STATUS_DEVICE_BUSY;
        else { ++r.generation; r.phase=Armed; r.length=0; }
    }
#endif
    if (NT_SUCCESS(s)) {
        bytes=offsetof(Reply,json)+r.length;
        CopyMemory(buffer,&r,bytes);
        if (!d->arrived) static_cast<Reply*>(buffer)->phase=Offline;
    }
    ReleaseSRWLockExclusive(&d->lock);
    WdfRequestCompleteWithInformation(request,s,bytes);
}

DISPLAYCONFIG_VIDEO_SIGNAL_INFO signal(UINT index, bool target) {
    UINT v[3]{};
    sunrise_mode(index,v);
    const auto width=v[0], height=v[1], hz=v[2];
    DISPLAYCONFIG_VIDEO_SIGNAL_INFO s{};
    s.activeSize={width,height};
    s.totalSize=s.activeSize;
    s.vSyncFreq={hz,1};
    s.hSyncFreq={height*hz,1};
    s.pixelRate=static_cast<UINT64>(width)*height*hz;
    s.AdditionalSignalInfo.videoStandard=255;
    s.AdditionalSignalInfo.vSyncFreqDivider=target?1:0;
    s.scanLineOrdering=DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE;
    return s;
}
NTSTATUS defaults(IDDCX_MONITOR,const IDARG_IN_GETDEFAULTDESCRIPTIONMODES* in,IDARG_OUT_GETDEFAULTDESCRIPTIONMODES* out) {
    const UINT count=sunrise_mode(0,nullptr);
    out->DefaultMonitorModeBufferOutputCount=count;
    out->PreferredMonitorModeIdx=0;
    if (!in->DefaultMonitorModeBufferInputCount) return STATUS_SUCCESS;
    if (in->DefaultMonitorModeBufferInputCount<count) return STATUS_BUFFER_TOO_SMALL;
    for (UINT i=0; i<count; ++i) {
        IDDCX_MONITOR_MODE m{};
        m.Size=sizeof(m);
        m.Origin=IDDCX_MONITOR_MODE_ORIGIN_DRIVER;
        m.MonitorVideoSignalInfo=signal(i,false);
        in->pDefaultMonitorModes[i]=m;
    }
    return STATUS_SUCCESS;
}
NTSTATUS targets(IDDCX_MONITOR,const IDARG_IN_QUERYTARGETMODES* in,IDARG_OUT_QUERYTARGETMODES* out) {
    const UINT count=sunrise_mode(0,nullptr);
    out->TargetModeBufferOutputCount=count;
    if (!in->TargetModeBufferInputCount) return STATUS_SUCCESS;
    if (in->TargetModeBufferInputCount<count) return STATUS_BUFFER_TOO_SMALL;
    for (UINT i=0; i<count; ++i) {
        IDDCX_TARGET_MODE m{};
        m.Size=sizeof(m);
        m.TargetVideoSignalInfo.targetVideoSignalInfo=signal(i,true);
        in->pTargetModes[i]=m;
    }
    return STATUS_SUCCESS;
}
NTSTATUS noEdid(const IDARG_IN_PARSEMONITORDESCRIPTION*,IDARG_OUT_PARSEMONITORDESCRIPTION*) {return STATUS_NOT_SUPPORTED;}
NTSTATUS commit(IDDCX_ADAPTER,const IDARG_IN_COMMITMODES*) {return STATUS_SUCCESS;}

NTSTATUS initialized(IDDCX_ADAPTER adapter,const IDARG_IN_ADAPTER_INIT_FINISHED* in) {
    if (!NT_SUCCESS(in->AdapterInitStatus)) return in->AdapterInitStatus;
    auto d=parent(adapter)->device;
    if (!d) return STATUS_DEVICE_NOT_READY;
    IDDCX_MONITOR_INFO info{};
    info.Size=sizeof(info);
    info.MonitorType=DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI;
    info.MonitorDescription.Size=sizeof(info.MonitorDescription);
    info.MonitorDescription.Type=IDDCX_MONITOR_DESCRIPTION_TYPE_EDID;
    info.MonitorContainerId={0x3c953635,0xbb38,0x407c,{0x83,0x21,0x64,0xce,0x39,0x14,0x41,0xc7}};
    WDF_OBJECT_ATTRIBUTES attr;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attr,Parent);
    IDARG_IN_MONITORCREATE spec{};
    spec.pMonitorInfo=&info;
    spec.ObjectAttributes=&attr;
    IDARG_OUT_MONITORCREATE created{};
    NTSTATUS s=IddCxMonitorCreate(adapter,&spec,&created);
    if (!NT_SUCCESS(s)) return s;
    parent(created.MonitorObject)->device=d;
    IDARG_OUT_MONITORARRIVAL result{};
    s=IddCxMonitorArrival(created.MonitorObject,&result);
    if (NT_SUCCESS(s)) {
        AcquireSRWLockExclusive(&d->lock);
        d->reply.adapter=result.OsAdapterLuid;
        d->reply.target=result.OsTargetId;
        d->arrived=true;
        ReleaseSRWLockExclusive(&d->lock);
    }
    return s;
}
NTSTATUS powerUp(WDFDEVICE device,WDF_POWER_DEVICE_STATE) {
    auto d=context(device);
    if (d->adapter) return STATUS_SUCCESS;
    IDDCX_ENDPOINT_VERSION version{};
    version.Size=sizeof(version);
    // IddCx rejects an all-zero endpoint version before creating the adapter.
    version.MajorVer=1;
    IDDCX_ADAPTER_CAPS caps{};
    caps.Size=sizeof(caps);
    caps.MaxMonitorsSupported=1;
    auto& endpoint=caps.EndPointDiagnostics;
    endpoint.Size=sizeof(endpoint);
    endpoint.GammaSupport=IDDCX_FEATURE_IMPLEMENTATION_NONE;
    endpoint.TransmissionType=IDDCX_TRANSMISSION_TYPE_WIRED_OTHER;
    endpoint.pEndPointFriendlyName=L"Sunrise Virtual Display";
    endpoint.pEndPointModelName=L"Sunrise VDD";
    endpoint.pEndPointManufacturerName=L"Sunrise";
    endpoint.pHardwareVersion=&version;
    endpoint.pFirmwareVersion=&version;
    WDF_OBJECT_ATTRIBUTES attr;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attr,Parent);
    IDARG_IN_ADAPTER_INIT in{};
    in.WdfDevice=device;
    in.pCaps=&caps;
    in.ObjectAttributes=&attr;
    IDARG_OUT_ADAPTER_INIT out{};
    NTSTATUS s=IddCxAdapterInitAsync(&in,&out);
    if (NT_SUCCESS(s)) {
        d->adapter=out.AdapterObject;
        parent(out.AdapterObject)->device=d;
    }
    return s;
}
NTSTATUS add(WDFDRIVER,PWDFDEVICE_INIT init) {
    WDF_FILEOBJECT_CONFIG files;
    WDF_FILEOBJECT_CONFIG_INIT(&files,WDF_NO_EVENT_CALLBACK,WDF_NO_EVENT_CALLBACK,fileCleanup);
    WdfDeviceInitSetFileObjectConfig(init,&files,WDF_NO_OBJECT_ATTRIBUTES);
    WDF_PNPPOWER_EVENT_CALLBACKS power;
    WDF_PNPPOWER_EVENT_CALLBACKS_INIT(&power);
    power.EvtDeviceD0Entry=powerUp;
    WdfDeviceInitSetPnpPowerEventCallbacks(init,&power);
    IDD_CX_CLIENT_CONFIG c;
    IDD_CX_CLIENT_CONFIG_INIT(&c);
    c.EvtIddCxDeviceIoControl=ioctl;
    c.EvtIddCxAdapterInitFinished=initialized;
    c.EvtIddCxAdapterCommitModes=commit;
    c.EvtIddCxParseMonitorDescription=noEdid;
    c.EvtIddCxMonitorGetDefaultDescriptionModes=defaults;
    c.EvtIddCxMonitorQueryTargetModes=targets;
    c.EvtIddCxMonitorAssignSwapChain=assign;
    c.EvtIddCxMonitorUnassignSwapChain=unassign;
    NTSTATUS s=IddCxDeviceInitConfig(init,&c);
    if (!NT_SUCCESS(s)) return s;
    WDF_OBJECT_ATTRIBUTES attr;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attr,Device);
    attr.EvtCleanupCallback=cleanup;
    WDFDEVICE device;
    s=WdfDeviceCreate(&init,&attr,&device);
    if (!NT_SUCCESS(s)) return s;
    context(device)->reply.version=1;
    s=IddCxDeviceInitialize(device);
    if (!NT_SUCCESS(s)) return s;
    return WdfDeviceCreateDeviceInterface(device,&InterfaceId,nullptr);
}
} // namespace

extern "C" NTSTATUS DriverEntry(PDRIVER_OBJECT driver,PUNICODE_STRING path) {
    WDF_DRIVER_CONFIG config;
    WDF_DRIVER_CONFIG_INIT(&config,add);
    return WdfDriverCreate(driver,path,WDF_NO_OBJECT_ATTRIBUTES,&config,WDF_NO_HANDLE);
}
