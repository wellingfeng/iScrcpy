// Optional pure-USB offline 60-120fps ReplayKit Broadcast Extension for iScrcpy.
// Encodes screen frames via VideoToolbox hardware H.264 (<15MB memory budget) and
// streams length-prefixed Annex-B packets over localhost TCP port 27183 (forwarded over USB via usbmux).

#import "SampleHandler.h"
#import <VideoToolbox/VideoToolbox.h>
#import <CoreMedia/CoreMedia.h>
#import <sys/socket.h>
#import <netinet/in.h>
#import <netinet/tcp.h>
#import <unistd.h>

static const uint16_t kVideoPort = 27183;
static const uint8_t kMagic[4] = { 'I', 'S', 'C', 'R' };

@interface SampleHandler () {
    VTCompressionSessionRef _session;
    int _listenFd;
    int _clientFd;
    int _encWidth;
    int _encHeight;
    NSData *_cachedParamSets;
    dispatch_queue_t _netQueue;
    BOOL _running;
}
@end

static void vtOutputCallback(
    void *outputCallbackRefCon,
    void *sourceFrameRefCon,
    OSStatus status,
    VTEncodeInfoFlags infoFlags,
    CMSampleBufferRef sampleBuffer
);

@implementation SampleHandler

- (void)broadcastStartedWithSetupInfo:(NSDictionary<NSString *, NSObject *> *)setupInfo {
    _listenFd = -1;
    _clientFd = -1;
    _running = YES;
    _netQueue = dispatch_queue_create("com.iscrcpy.broadcast.net", DISPATCH_QUEUE_SERIAL);
    [self startTcpServer];
}

- (void)broadcastFinished {
    _running = NO;
    if (_session) {
        VTCompressionSessionInvalidate(_session);
        CFRelease(_session);
        _session = NULL;
    }
    if (_clientFd >= 0) { close(_clientFd); _clientFd = -1; }
    if (_listenFd >= 0) { close(_listenFd); _listenFd = -1; }
}

- (void)startTcpServer {
    _listenFd = socket(AF_INET, SOCK_STREAM, 0);
    if (_listenFd < 0) return;
    int yes = 1;
    setsockopt(_listenFd, SOL_SOCKET, SO_REUSEADDR, &yes, sizeof(yes));

    struct sockaddr_in addr = {0};
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    addr.sin_port = htons(kVideoPort);

    if (bind(_listenFd, (struct sockaddr *)&addr, sizeof(addr)) != 0 || listen(_listenFd, 2) != 0) {
        close(_listenFd);
        _listenFd = -1;
        return;
    }

    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        while (self->_running && self->_listenFd >= 0) {
            int cfd = accept(self->_listenFd, NULL, NULL);
            if (cfd < 0) continue;
            int one = 1;
            setsockopt(cfd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));
            dispatch_sync(self->_netQueue, ^{
                if (self->_clientFd >= 0) close(self->_clientFd);
                self->_clientFd = cfd;
            });
            // Force immediate keyframe for newly attached PC client
            if (self->_session) {
                VTSessionSetProperty(self->_session, kVTCompressionPropertyKey_MaxKeyFrameInterval, (__bridge CFTypeRef)@(60));
            }
        }
    });
}

- (void)ensureEncoderForWidth:(int)w height:(int)h {
    // Clamp to 1920 long-edge to stay well under ReplayKit's 50MB memory ceiling
    int longEdge = (w > h) ? w : h;
    if (longEdge > 1920) {
        float scale = 1920.0f / (float)longEdge;
        w = ((int)(w * scale)) & ~1;
        h = ((int)(h * scale)) & ~1;
    }
    if (_session && _encWidth == w && _encHeight == h) return;

    if (_session) {
        VTCompressionSessionInvalidate(_session);
        CFRelease(_session);
        _session = NULL;
    }
    _encWidth = w;
    _encHeight = h;

    OSStatus st = VTCompressionSessionCreate(
        NULL, w, h, kCMVideoCodecType_H264,
        NULL, NULL, NULL,
        vtOutputCallback, (__bridge void *)self,
        &_session
    );
    if (st != noErr || !_session) return;

    VTSessionSetProperty(_session, kVTCompressionPropertyKey_RealTime, kCFBooleanTrue);
    VTSessionSetProperty(_session, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse);
    VTSessionSetProperty(_session, kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_High_AutoLevel);
    VTSessionSetProperty(_session, kVTCompressionPropertyKey_ExpectedFrameRate, (__bridge CFTypeRef)@(60));
    VTSessionSetProperty(_session, kVTCompressionPropertyKey_AverageBitRate, (__bridge CFTypeRef)@(8000000));
    VTSessionSetProperty(_session, kVTCompressionPropertyKey_MaxKeyFrameInterval, (__bridge CFTypeRef)@(60));
    VTCompressionSessionPrepareToEncodeFrames(_session);
}

- (void)processSampleBuffer:(CMSampleBufferRef)sampleBuffer withType:(RPSampleBufferType)sampleBufferType {
    if (sampleBufferType != RPSampleBufferTypeVideo) return;
    CVImageBufferRef img = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (!img) return;
    int w = (int)CVPixelBufferGetWidth(img);
    int h = (int)CVPixelBufferGetHeight(img);
    [self ensureEncoderForWidth:w height:h];
    if (!_session) return;

    CMTime pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer);
    VTCompressionSessionEncodeFrame(_session, img, pts, kCMTimeInvalid, NULL, NULL, NULL);
}

- (void)sendAnnexB:(NSData *)payload keyframe:(BOOL)isKey ptsUs:(uint64_t)ptsUs {
    dispatch_async(_netQueue, ^{
        if (self->_clientFd < 0) return;
        uint8_t hdr[20];
        memcpy(hdr, kMagic, 4);
        hdr[4] = 1; // H.264
        hdr[5] = isKey ? 1 : 0;
        hdr[6] = 0;
        hdr[7] = 0;
        uint64_t ptsBe = OSSwapHostToBigInt64(ptsUs);
        memcpy(hdr + 8, &ptsBe, 8);
        uint32_t lenBe = OSSwapHostToBigInt32((uint32_t)payload.length);
        memcpy(hdr + 16, &lenBe, 4);

        if (send(self->_clientFd, hdr, sizeof(hdr), MSG_NOSIGNAL) != (ssize_t)sizeof(hdr) ||
            send(self->_clientFd, payload.bytes, payload.length, MSG_NOSIGNAL) != (ssize_t)payload.length) {
            close(self->_clientFd);
            self->_clientFd = -1;
        }
    });
}

@end

static void vtOutputCallback(
    void *outputCallbackRefCon,
    void *sourceFrameRefCon,
    OSStatus status,
    VTEncodeInfoFlags infoFlags,
    CMSampleBufferRef sampleBuffer
) {
    if (status != noErr || !sampleBuffer || !CMSampleBufferDataIsReady(sampleBuffer)) return;
    SampleHandler *handler = (__bridge SampleHandler *)outputCallbackRefCon;

    CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, false);
    BOOL isKey = YES;
    if (attachments && CFArrayGetCount(attachments) > 0) {
        CFDictionaryRef dict = CFArrayGetValueAtIndex(attachments, 0);
        if (CFDictionaryContainsKey(dict, kCMSampleAttachmentKey_NotSync)) {
            isKey = !CFBooleanGetValue(CFDictionaryGetValue(dict, kCMSampleAttachmentKey_NotSync));
        }
    }

    static const uint8_t startCode[4] = { 0x00, 0x00, 0x00, 0x01 };
    NSMutableData *annexB = [NSMutableData data];

    if (isKey) {
        CMFormatDescriptionRef fmt = CMSampleBufferGetFormatDescription(sampleBuffer);
        const uint8_t *sps = NULL, *pps = NULL;
        size_t spsLen = 0, ppsLen = 0;
        if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(fmt, 0, &sps, &spsLen, NULL, NULL) == noErr &&
            CMVideoFormatDescriptionGetH264ParameterSetAtIndex(fmt, 1, &pps, &ppsLen, NULL, NULL) == noErr) {
            [annexB appendBytes:startCode length:4];
            [annexB appendBytes:sps length:spsLen];
            [annexB appendBytes:startCode length:4];
            [annexB appendBytes:pps length:ppsLen];
        }
    }

    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sampleBuffer);
    size_t totalLen = 0;
    char *dataPtr = NULL;
    if (CMBlockBufferGetDataPointer(block, 0, NULL, &totalLen, &dataPtr) == kCMBlockBufferNoErr) {
        size_t offset = 0;
        while (offset + 4 <= totalLen) {
            uint32_t nalLen = 0;
            memcpy(&nalLen, dataPtr + offset, 4);
            nalLen = CFSwapInt32BigToHost(nalLen);
            offset += 4;
            if (offset + nalLen > totalLen) break;
            [annexB appendBytes:startCode length:4];
            [annexB appendBytes:dataPtr + offset length:nalLen];
            offset += nalLen;
        }
    }

    CMTime pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer);
    uint64_t ptsUs = CMTIME_IS_VALID(pts) ? (uint64_t)(CMTimeGetSeconds(pts) * 1e6) : 0;
    if (annexB.length > 0) {
        [handler sendAnnexB:annexB keyframe:isKey ptsUs:ptsUs];
    }
}
