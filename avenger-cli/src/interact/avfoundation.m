// This file is built only for the macOS CLI. Rust owns the retained writer
// between open and close. No NSApplication or window is required.
#import <AppKit/AppKit.h>
#import <AVFoundation/AVFoundation.h>

@interface AvengerMovie : NSObject
@property(nonatomic, strong) AVAssetWriter *writer;
@property(nonatomic, strong) AVAssetWriterInputPixelBufferAdaptor *adapter;
@property(nonatomic) int width, height, rate;
@property(nonatomic) int64_t count;
@end
@implementation AvengerMovie
@end

static void failure(char *message, NSError *error, NSString *fallback) {
    snprintf(message, 1024, "%s", (error.description ?: fallback).UTF8String);
}

void *av_movie_open(const char *path, bool mov, int w, int h, int rate, char *message) {
    @autoreleasepool {
        @try {
            AvengerMovie *m = [AvengerMovie new];
            m.width = w;
            m.height = h;
            m.rate = rate;
            NSURL *url = [NSURL fileURLWithFileSystemRepresentation:path isDirectory:NO relativeToURL:nil];
            NSError *error = nil;
            m.writer = [AVAssetWriter assetWriterWithURL:url
                fileType:mov ? AVFileTypeQuickTimeMovie : AVFileTypeMPEG4 error:&error];
            if (!m.writer) {
                failure(message, error, @"cannot open movie");
                return NULL;
            }
            NSNumber *width = @((w + 1) & ~1), *height = @((h + 1) & ~1);
            NSDictionary *settings = @{AVVideoCodecKey: AVVideoCodecTypeH264,
                AVVideoWidthKey: width, AVVideoHeightKey: height};
            AVAssetWriterInput *input = [AVAssetWriterInput
                assetWriterInputWithMediaType:AVMediaTypeVideo outputSettings:settings];
            input.mediaTimeScale = rate;
            NSDictionary *attrs = @{(id)kCVPixelBufferWidthKey: width,
                (id)kCVPixelBufferHeightKey: height,
                (id)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_32BGRA)};
            m.adapter = [AVAssetWriterInputPixelBufferAdaptor
                assetWriterInputPixelBufferAdaptorWithAssetWriterInput:input sourcePixelBufferAttributes:attrs];
            if (![m.writer canAddInput:input]) {
                failure(message, nil, @"unsupported H.264 settings");
                return NULL;
            }
            [m.writer addInput:input];
            if (![m.writer startWriting]) {
                failure(message, m.writer.error, @"cannot start writer");
                return NULL;
            }
            [m.writer startSessionAtSourceTime:kCMTimeZero];
            return (__bridge_retained void *)m;
        } @catch (NSException *exception) {
            failure(message, nil, exception.reason);
            return NULL;
        }
    }
}

bool av_movie_write(void *handle, const uint8_t *rgba, char *message) {
    @autoreleasepool {
        AvengerMovie *m = (__bridge AvengerMovie *)handle;
        AVAssetWriterInput *input = m.adapter.assetWriterInput;
        while (!input.readyForMoreMediaData) {
            if (m.writer.status != AVAssetWriterStatusWriting) {
                failure(message, m.writer.error, @"writer stopped accepting frames");
                return false;
            }
            [NSThread sleepForTimeInterval:0.001];
        }
        CVPixelBufferRef frame = NULL;
        CVPixelBufferPoolRef pool = m.adapter.pixelBufferPool;
        if (!pool || CVPixelBufferPoolCreatePixelBuffer(NULL, pool, &frame) != kCVReturnSuccess) {
            failure(message, m.writer.error, @"cannot allocate a pixel buffer");
            return false;
        }
        if (CVPixelBufferLockBaseAddress(frame, 0) != kCVReturnSuccess) {
            CVPixelBufferRelease(frame);
            failure(message, nil, @"cannot map a pixel buffer");
            return false;
        }
        size_t stride = CVPixelBufferGetBytesPerRow(frame);
        uint8_t *base = CVPixelBufferGetBaseAddress(frame);
        for (int y = 0; y < (int)CVPixelBufferGetHeight(frame); ++y) {
            uint8_t *out = base + y * stride;
            const uint8_t *src = rgba + (size_t)MIN(y, m.height - 1) * m.width * 4;
            for (int x = 0; x < (int)CVPixelBufferGetWidth(frame); ++x) {
                const uint8_t *p = src + 4 * MIN(x, m.width - 1);
                *out++ = p[2]; *out++ = p[1]; *out++ = p[0]; *out++ = p[3];
            }
        }
        CVPixelBufferUnlockBaseAddress(frame, 0);
        BOOL ok = [m.adapter appendPixelBuffer:frame withPresentationTime:CMTimeMake(m.count, m.rate)];
        CVPixelBufferRelease(frame);
        if (!ok) failure(message, m.writer.error, @"cannot append frame");
        else ++m.count;
        return ok;
    }
}

bool av_movie_close(void *handle, bool finish, char *message) {
    @autoreleasepool {
        AvengerMovie *m = (__bridge_transfer AvengerMovie *)handle;
        if (!finish) {
            if (m.writer.status == AVAssetWriterStatusWriting) [m.writer cancelWriting];
            return false;
        }
        [m.writer endSessionAtSourceTime:CMTimeMake(m.count, m.rate)];
        [m.adapter.assetWriterInput markAsFinished];
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        [m.writer finishWritingWithCompletionHandler:^{ dispatch_semaphore_signal(done); }];
        dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
        if (m.writer.status == AVAssetWriterStatusCompleted) return true;
        failure(message, m.writer.error, @"cannot finish movie");
        return false;
    }
}

// Return premultiplied RGBA and the hotspot in top-left pixel coordinates.
// The selector comes from a closed list of public AppKit class methods.
bool av_cursor(const char *name, float scale, uint8_t *pixels, int side, int *hot) {
    @autoreleasepool {
        @try {
            SEL selector = NSSelectorFromString([NSString stringWithUTF8String:name]);
            if (![NSCursor respondsToSelector:selector]) return false;
            NSCursor *(*get)(id, SEL) = (void *)[NSCursor methodForSelector:selector];
            NSCursor *cursor = get(NSCursor.class, selector);
            NSImage *image = cursor.image;
            if (!image || image.size.width * scale > side || image.size.height * scale > side) return false;
            CGColorSpaceRef space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
            CGContextRef ctx = CGBitmapContextCreate(pixels, side, side, 8, side * 4, space,
                kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big);
            CGColorSpaceRelease(space);
            if (!ctx) return false;
            [NSGraphicsContext saveGraphicsState];
            NSGraphicsContext.currentContext = [NSGraphicsContext graphicsContextWithCGContext:ctx flipped:NO];
            CGContextTranslateCTM(ctx, 0, side - image.size.height * scale);
            CGContextScaleCTM(ctx, scale, scale);
            [image drawAtPoint:NSZeroPoint fromRect:NSZeroRect operation:NSCompositingOperationCopy fraction:1];
            [NSGraphicsContext restoreGraphicsState];
            CGContextRelease(ctx);
            hot[0] = lround(cursor.hotSpot.x * scale);
            hot[1] = lround(cursor.hotSpot.y * scale);
            return true;
        } @catch (NSException *exception) {
            return false;
        }
    }
}
