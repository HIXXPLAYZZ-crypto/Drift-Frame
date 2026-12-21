#import "DriftframeMac.h"

#import <AVFoundation/AVFoundation.h>
#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <QuartzCore/QuartzCore.h>
#import <ServiceManagement/ServiceManagement.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#import <mach/mach.h>
#include <math.h>
#include <stdio.h>
#include <string.h>

static void *const kPlayerReadyCtx = (void *)&kPlayerReadyCtx;
static const NSUInteger kMaxLogBytes = 512 * 1024;

@interface DfDesktopWindow : NSWindow
@end

@implementation DfDesktopWindow
- (BOOL)canBecomeKeyWindow { return NO; }
- (BOOL)canBecomeMainWindow { return NO; }
@end

@interface DfController : NSObject <NSApplicationDelegate, NSWindowDelegate>
@property (nonatomic, assign) DfEventCallback callback;
@property (nonatomic, assign) void *callbackCtx;

@property (nonatomic, strong) DfDesktopWindow *desktopWindow;
@property (nonatomic, strong) CALayer *stillLayer;
@property (nonatomic, strong) AVQueuePlayer *player;
@property (nonatomic, strong) AVPlayerLooper *looper;
@property (nonatomic, strong) AVPlayerLayer *playerLayer;
@property (nonatomic, assign) BOOL observingPlayerReady;

@property (nonatomic, strong) NSString *currentPath;
@property (nonatomic, strong) NSString *stillPath;
@property (nonatomic, assign) double stillTimestampSec;
@property (nonatomic, assign) BOOL hasStill;
@property (nonatomic, strong) AVAssetImageGenerator *activeImageGen;
@property (nonatomic, assign) uint64_t stillGeneration;
@property (nonatomic, assign) uint64_t playerGeneration;
@property (nonatomic, assign) BOOL playerSeekReady;
@property (nonatomic, assign) BOOL awaitingReveal;

@property (nonatomic, assign) double trimStart;
@property (nonatomic, assign) double trimEnd;
@property (nonatomic, assign) BOOL fitFill;
@property (nonatomic, assign) BOOL paused;
@property (nonatomic, assign) BOOL unloaded;
@property (nonatomic, assign) double savedPositionSec;
@property (nonatomic, assign) double durationSec;
@property (nonatomic, assign) double sourceFps;
@property (nonatomic, assign) int sourceW;
@property (nonatomic, assign) int sourceH;
@property (nonatomic, assign) double lastResumeMs;
@property (nonatomic, assign) uint64_t loopCount;
@property (nonatomic, assign) CFAbsoluteTime lastResumeStart;

@property (nonatomic, strong) NSTimer *unloadTimer;
@property (nonatomic, strong) NSStatusItem *statusItem;
@property (nonatomic, strong) NSMenuItem *pauseMenuItem;

@property (nonatomic, strong) NSWindow *uiWindow;
@property (nonatomic, strong) NSTextField *statusLabel;
@property (nonatomic, strong) NSTextField *fileLabel;
@property (nonatomic, strong) NSButton *pauseButton;
@property (nonatomic, strong) NSButton *fitButton;
@property (nonatomic, strong) NSButton *pauseAppSwitch;
@property (nonatomic, strong) NSButton *pauseLockSwitch;
@property (nonatomic, strong) NSButton *loginSwitch;
@property (nonatomic, assign) BOOL isStartingQuiet;
@property (nonatomic, strong) NSString *logFilePath;
@end

static DfController *g_ctrl = nil;

static void copy_cstr(char *dst, int len, NSString *src) {
    if (!dst || len <= 0) return;
    const char *utf8 = src ? [src UTF8String] : "";
    snprintf(dst, (size_t)len, "%s", utf8 ? utf8 : "");
}

@implementation DfController

- (instancetype)init {
    self = [super init];
    if (self) {
        NSString *logDir = [NSHomeDirectory() stringByAppendingPathComponent:@"Library/Logs/Driftframe"];
        [[NSFileManager defaultManager] createDirectoryAtPath:logDir
                                  withIntermediateDirectories:YES
                                                   attributes:nil
                                                        error:nil];
        _logFilePath = [logDir stringByAppendingPathComponent:@"macos-transitions.log"];
    }
    return self;
}

- (void)logEvent:(NSString *)tag detail:(NSString *)detail {
    NSWindow *w = self.desktopWindow;
    BOOL winVis = w ? w.isVisible : NO;
    BOOL winSpace = w ? w.isOnActiveSpace : NO;
    NSWindowOcclusionState occ = w ? w.occlusionState : 0;
    NSInteger lvl = w ? w.level : 0;
    BOOL layerHidden = self.playerLayer ? self.playerLayer.hidden : YES;
    BOOL layerReady = self.playerLayer ? self.playerLayer.readyForDisplay : NO;
    BOOL hasPlayer = (self.player != nil && self.playerLayer.player != nil);
    float rate = self.player ? self.player.rate : 0.0f;
    NSString *line = [NSString stringWithFormat:
        @"%.3f [%@] %@ | win(vis=%d space=%d occ=%lu lvl=%ld) layer(hid=%d ready=%d attached=%d rate=%.2f pGen=%llu) still(has=%d sGen=%llu) state(paused=%d unloaded=%d pos=%.2f ttff=%.1fms rss=%.1fMB)\n",
        CFAbsoluteTimeGetCurrent(),
        tag ?: @"ev",
        detail ?: @"",
        winVis, winSpace, (unsigned long)occ, (long)lvl,
        layerHidden, layerReady, hasPlayer, rate,
        (unsigned long long)self.playerGeneration,
        self.hasStill, (unsigned long long)self.stillGeneration,
        self.paused, self.unloaded, self.savedPositionSec,
        self.lastResumeMs, df_mac_process_rss_mb()];

    NSLog(@"%@", line);
    if (!self.logFilePath) return;

    NSFileManager *fm = [NSFileManager defaultManager];
    NSDictionary *attrs = [fm attributesOfItemAtPath:self.logFilePath error:nil];
    if (attrs && [attrs fileSize] > kMaxLogBytes) {
        NSString *prev = [self.logFilePath stringByAppendingString:@".prev"];
        [fm removeItemAtPath:prev error:nil];
        [fm moveItemAtPath:self.logFilePath toPath:prev error:nil];
    }
    NSData *data = [line dataUsingEncoding:NSUTF8StringEncoding];
    if (!data) return;
    if (![fm fileExistsAtPath:self.logFilePath]) {
        [data writeToFile:self.logFilePath atomically:YES];
    } else {
        NSFileHandle *fh = [NSFileHandle fileHandleForWritingAtPath:self.logFilePath];
        if (fh) {
            [fh seekToEndOfFile];
            [fh writeData:data];
            [fh closeFile];
        }
    }
}

- (void)emit:(int)kind detail:(NSString *)detail {
    if (self.callback) {
        self.callback(self.callbackCtx, kind, detail ? [detail UTF8String] : "");
    }
}

- (void)setupObservers {
    NSNotificationCenter *ws = [[NSWorkspace sharedWorkspace] notificationCenter];
    [ws addObserver:self selector:@selector(onAppActivated:) name:NSWorkspaceDidActivateApplicationNotification object:nil];
    [ws addObserver:self selector:@selector(onSpaceChanged:) name:NSWorkspaceActiveSpaceDidChangeNotification object:nil];
    [ws addObserver:self selector:@selector(onWillSleep:) name:NSWorkspaceWillSleepNotification object:nil];
    [ws addObserver:self selector:@selector(onDidWake:) name:NSWorkspaceDidWakeNotification object:nil];
    [ws addObserver:self selector:@selector(onScreensDidSleep:) name:NSWorkspaceScreensDidSleepNotification object:nil];
    [ws addObserver:self selector:@selector(onScreensDidWake:) name:NSWorkspaceScreensDidWakeNotification object:nil];

    NSDistributedNotificationCenter *dnc = [NSDistributedNotificationCenter defaultCenter];
    [dnc addObserver:self selector:@selector(onScreenLocked:) name:@"com.apple.screenIsLocked" object:nil];
    [dnc addObserver:self selector:@selector(onScreenUnlocked:) name:@"com.apple.screenIsUnlocked" object:nil];

    [[NSNotificationCenter defaultCenter] addObserver:self
                                             selector:@selector(onScreenParamsChanged:)
                                                 name:NSApplicationDidChangeScreenParametersNotification
                                               object:nil];
}

- (void)removeObservers {
    [self stopObservingPlayerLayer];
    [[[NSWorkspace sharedWorkspace] notificationCenter] removeObserver:self];
    [[NSDistributedNotificationCenter defaultCenter] removeObserver:self];
    [[NSNotificationCenter defaultCenter] removeObserver:self];
}

- (void)startObservingPlayerLayer {
    if (self.playerLayer && !self.observingPlayerReady) {
        [self.playerLayer addObserver:self
                           forKeyPath:@"readyForDisplay"
                              options:(NSKeyValueObservingOptionInitial | NSKeyValueObservingOptionNew)
                              context:kPlayerReadyCtx];
        self.observingPlayerReady = YES;
    }
}

- (void)stopObservingPlayerLayer {
    if (self.playerLayer && self.observingPlayerReady) {
        [self.playerLayer removeObserver:self forKeyPath:@"readyForDisplay" context:kPlayerReadyCtx];
        self.observingPlayerReady = NO;
    }
}

- (void)observeValueForKeyPath:(NSString *)keyPath
                      ofObject:(id)object
                        change:(NSDictionary<NSKeyValueChangeKey, id> *)change
                       context:(void *)context {
    if (context == kPlayerReadyCtx && object == self.playerLayer && [keyPath isEqualToString:@"readyForDisplay"]) {
        BOOL ready = self.playerLayer.readyForDisplay;
        uint64_t myGen = self.playerGeneration;
        dispatch_async(dispatch_get_main_queue(), ^{
            if (myGen != self.playerGeneration) return;
            if (!ready) {
                /* If the video layer ever drops its frame (e.g. Space/fullscreen transition),
                 * immediately hide it so the cached still layer stays visible without flashing black. */
                if (!self.playerLayer.hidden && self.hasStill) {
                    [CATransaction begin];
                    [CATransaction setDisableActions:YES];
                    self.playerLayer.hidden = YES;
                    [CATransaction commit];
                    [self logEvent:@"layer_lost_ready" detail:@"covered_by_still"];
                } else {
                    [self logEvent:@"layer_not_ready" detail:@"waiting"];
                }
                return;
            }
            [self revealPlayerIfReadyForGeneration:myGen];
        });
        return;
    }
    [super observeValueForKeyPath:keyPath ofObject:object change:change context:context];
}

- (void)revealPlayerIfReadyForGeneration:(uint64_t)gen {
    if (gen != self.playerGeneration) return;
    if (self.paused || self.unloaded || !self.player || !self.playerLayer) return;
    if (!self.playerSeekReady || !self.playerLayer.readyForDisplay) return;

    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    self.playerLayer.hidden = NO;
    [CATransaction commit];

    if (self.awaitingReveal) {
        self.awaitingReveal = NO;
        if (self.lastResumeStart > 0.0) {
            self.lastResumeMs = (CFAbsoluteTimeGetCurrent() - self.lastResumeStart) * 1000.0;
        }
        [self logEvent:@"reveal_player" detail:@"frame_ready"];
    }
    /* Ensure we hold one fresh bounded still for the current video in case the next
     * focus change or 10s idle release unloads the decoder. */
    if (!self.hasStill || ![self.stillPath isEqualToString:self.currentPath]) {
        [self captureStillAsyncAtTime:self.savedPositionSec path:self.currentPath];
    }
}

- (void)cancelPendingStillCapture {
    self.stillGeneration += 1;
    if (self.activeImageGen) {
        [self.activeImageGen cancelAllCGImageGeneration];
        self.activeImageGen = nil;
    }
}

- (void)captureStillAsyncAtTime:(double)timeSec path:(NSString *)path {
    if (!path || path.length == 0) return;
    [self cancelPendingStillCapture];
    uint64_t myGen = self.stillGeneration;
    NSString *targetPath = [path copy];
    double clamped = MAX(0.0, timeSec);

    NSURL *url = [NSURL fileURLWithPath:targetPath];
    AVURLAsset *asset = [AVURLAsset URLAssetWithURL:url options:nil];
    AVAssetImageGenerator *gen = [AVAssetImageGenerator assetImageGeneratorWithAsset:asset];
    gen.appliesPreferredTrackTransform = YES;
    gen.maximumSize = CGSizeMake(1280, 720);
    gen.requestedTimeToleranceBefore = CMTimeMakeWithSeconds(0.5, 600);
    gen.requestedTimeToleranceAfter = CMTimeMakeWithSeconds(0.5, 600);
    self.activeImageGen = gen;

    CMTime req = CMTimeMakeWithSeconds(clamped, 600);
    NSValue *val = [NSValue valueWithCMTime:req];
    __weak DfController *weakSelf = self;
    [gen generateCGImagesAsynchronouslyForTimes:@[ val ]
                              completionHandler:^(CMTime requestedTime,
                                                  CGImageRef image,
                                                  CMTime actualTime,
                                                  AVAssetImageGeneratorResult result,
                                                  NSError *error) {
        (void)requestedTime;
        (void)actualTime;
        (void)error;
        if (image) {
            CGImageRetain(image);
        }
        dispatch_async(dispatch_get_main_queue(), ^{
            DfController *strong = weakSelf;
            if (!strong || myGen != strong.stillGeneration) {
                if (image) CGImageRelease(image);
                return;
            }
            strong.activeImageGen = nil;
            if (result == AVAssetImageGeneratorSucceeded && image &&
                [strong.currentPath isEqualToString:targetPath]) {
                [CATransaction begin];
                [CATransaction setDisableActions:YES];
                strong.stillLayer.contents = (__bridge id)image;
                strong.stillLayer.contentsGravity = strong.fitFill
                    ? kCAGravityResizeAspectFill
                    : kCAGravityResizeAspect;
                [CATransaction commit];
                strong.stillPath = targetPath;
                strong.stillTimestampSec = clamped;
                strong.hasStill = YES;
                [strong logEvent:@"still_ready" detail:[NSString stringWithFormat:@"t=%.2f", clamped]];
            }
            if (image) CGImageRelease(image);
        });
    }];
}

- (void)ensureDesktopWindowVisibleForReason:(NSString *)reason {
    if (!self.desktopWindow) return;
    /* Never raise above kCGDesktopWindowLevel and never orderBack unnecessarily
     * during ordinary focus switches while already visible. */
    if (!self.desktopWindow.isVisible) {
        [self.desktopWindow orderBack:nil];
        [self logEvent:@"window_reordered" detail:reason];
    }
}

- (void)onAppActivated:(NSNotification *)n {
    NSRunningApplication *app = n.userInfo[NSWorkspaceApplicationKey];
    NSString *bid = app.bundleIdentifier ?: @"unknown";
    [self logEvent:@"app_activated" detail:bid];
    if ([bid isEqualToString:@"com.apple.finder"]) {
        /* macOS does not expose partial desktop exposure behind small windows without
         * Accessibility permissions or polling. Only Finder activation is treated as
         * desktop-active; we never request broad permissions. */
        [self emit:DF_EV_FG_DESKTOP detail:bid];
    } else if ([bid isEqualToString:[[NSBundle mainBundle] bundleIdentifier]]) {
        [self emit:DF_EV_FG_SELF detail:bid];
    } else {
        [self emit:DF_EV_FG_APP detail:bid];
    }
}

- (void)onSpaceChanged:(NSNotification *)n {
    (void)n;
    [self logEvent:@"space_changed" detail:@""];
    [self ensureDesktopWindowVisibleForReason:@"space_changed"];
    [self emit:DF_EV_SPACE_CHANGED detail:@""];
}

- (void)onWillSleep:(NSNotification *)n { (void)n; [self logEvent:@"sleep" detail:@"system"]; [self emit:DF_EV_SLEEP detail:@""]; }
- (void)onDidWake:(NSNotification *)n { (void)n; [self logEvent:@"wake" detail:@"system"]; [self ensureDesktopWindowVisibleForReason:@"wake"]; [self emit:DF_EV_WAKE detail:@""]; }
- (void)onScreensDidSleep:(NSNotification *)n { (void)n; [self logEvent:@"sleep" detail:@"screens"]; [self emit:DF_EV_SLEEP detail:@"screens"]; }
- (void)onScreensDidWake:(NSNotification *)n { (void)n; [self logEvent:@"wake" detail:@"screens"]; [self ensureDesktopWindowVisibleForReason:@"screens_wake"]; [self emit:DF_EV_WAKE detail:@"screens"]; }
- (void)onScreenLocked:(NSNotification *)n { (void)n; [self logEvent:@"lock" detail:@""]; [self emit:DF_EV_LOCKED detail:@""]; }
- (void)onScreenUnlocked:(NSNotification *)n { (void)n; [self logEvent:@"unlock" detail:@""]; [self ensureDesktopWindowVisibleForReason:@"unlock"]; [self emit:DF_EV_UNLOCKED detail:@""]; }

- (void)onScreenParamsChanged:(NSNotification *)n {
    (void)n;
    if (self.desktopWindow) {
        NSScreen *scr = [NSScreen mainScreen];
        if (scr) {
            [self.desktopWindow setFrame:scr.frame display:YES];
            [CATransaction begin];
            [CATransaction setDisableActions:YES];
            self.stillLayer.frame = self.desktopWindow.contentView.bounds;
            self.playerLayer.frame = self.desktopWindow.contentView.bounds;
            [CATransaction commit];
        }
    }
    [self logEvent:@"screen_changed" detail:@""];
    [self ensureDesktopWindowVisibleForReason:@"screen_changed"];
    [self emit:DF_EV_SCREEN_CHANGED detail:@""];
}

- (void)setupStatusItem {
    self.statusItem = [[NSStatusBar systemStatusBar] statusItemWithLength:NSVariableStatusItemLength];
    self.statusItem.button.title = @"DF";
    self.statusItem.button.toolTip = @"Driftframe";

    NSMenu *menu = [[NSMenu alloc] init];
    [menu addItemWithTitle:@"Open Driftframe" action:@selector(menuOpen:) keyEquivalent:@""].target = self;
    self.pauseMenuItem = [menu addItemWithTitle:@"Pause" action:@selector(menuTogglePause:) keyEquivalent:@""];
    self.pauseMenuItem.target = self;
    [menu addItem:[NSMenuItem separatorItem]];
    [menu addItemWithTitle:@"Quit Driftframe" action:@selector(menuQuit:) keyEquivalent:@"q"].target = self;
    self.statusItem.menu = menu;
}

- (void)menuOpen:(id)sender { (void)sender; [self emit:DF_EV_TRAY_OPEN detail:@""]; }
- (void)menuTogglePause:(id)sender { (void)sender; [self emit:DF_EV_TRAY_TOGGLE_PAUSE detail:@""]; }
- (void)menuQuit:(id)sender { (void)sender; [self emit:DF_EV_TRAY_QUIT detail:@""]; }

- (void)buildControlWindow {
    if (self.uiWindow) return;
    NSRect frame = NSMakeRect(200, 200, 480, 360);
    self.uiWindow = [[NSWindow alloc] initWithContentRect:frame
                                                styleMask:(NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskMiniaturizable)
                                                  backing:NSBackingStoreBuffered
                                                    defer:NO];
    self.uiWindow.title = @"Driftframe";
    self.uiWindow.appearance = [NSAppearance appearanceNamed:NSAppearanceNameDarkAqua];
    self.uiWindow.backgroundColor = [NSColor colorWithRed:0.08 green:0.08 blue:0.08 alpha:1.0];
    self.uiWindow.releasedWhenClosed = NO;
    self.uiWindow.delegate = self;

    NSView *cv = self.uiWindow.contentView;
    NSTextField *hdr = [NSTextField labelWithString:@"Driftframe"];
    hdr.frame = NSMakeRect(24, 304, 220, 32);
    hdr.font = [NSFont systemFontOfSize:22 weight:NSFontWeightSemibold];
    hdr.textColor = [NSColor colorWithWhite:0.95 alpha:1.0];
    [cv addSubview:hdr];

    self.fileLabel = [NSTextField labelWithString:@"No wallpaper applied"];
    self.fileLabel.frame = NSMakeRect(24, 266, 432, 22);
    self.fileLabel.textColor = [NSColor colorWithWhite:0.65 alpha:1.0];
    [cv addSubview:self.fileLabel];

    NSButton *chooseBtn = [NSButton buttonWithTitle:@"Choose Video" target:self action:@selector(uiChoose:)];
    chooseBtn.frame = NSMakeRect(24, 218, 130, 32);
    [cv addSubview:chooseBtn];

    self.pauseButton = [NSButton buttonWithTitle:@"Pause" target:self action:@selector(uiTogglePause:)];
    self.pauseButton.frame = NSMakeRect(166, 218, 100, 32);
    [cv addSubview:self.pauseButton];

    self.fitButton = [NSButton buttonWithTitle:@"Fill" target:self action:@selector(uiToggleFit:)];
    self.fitButton.frame = NSMakeRect(278, 218, 90, 32);
    [cv addSubview:self.fitButton];

    self.pauseAppSwitch = [NSButton checkboxWithTitle:@"Pause when an app is in front" target:self action:@selector(uiTogglePauseApp:)];
    self.pauseAppSwitch.frame = NSMakeRect(24, 162, 380, 24);
    [cv addSubview:self.pauseAppSwitch];

    self.pauseLockSwitch = [NSButton checkboxWithTitle:@"Pause on lock or sleep" target:self action:@selector(uiTogglePauseLock:)];
    self.pauseLockSwitch.frame = NSMakeRect(24, 132, 380, 24);
    [cv addSubview:self.pauseLockSwitch];

    self.loginSwitch = [NSButton checkboxWithTitle:@"Start at login (SMAppService)" target:self action:@selector(uiToggleLogin:)];
    self.loginSwitch.frame = NSMakeRect(24, 102, 380, 24);
    [cv addSubview:self.loginSwitch];

    NSButton *clearBtn = [NSButton buttonWithTitle:@"Clear History" target:self action:@selector(uiClearHistory:)];
    clearBtn.frame = NSMakeRect(24, 52, 120, 28);
    [cv addSubview:clearBtn];

    self.statusLabel = [NSTextField labelWithString:@"Ready"];
    self.statusLabel.frame = NSMakeRect(24, 18, 432, 20);
    self.statusLabel.textColor = [NSColor colorWithWhite:0.60 alpha:1.0];
    self.statusLabel.font = [NSFont systemFontOfSize:12];
    [cv addSubview:self.statusLabel];
}

- (void)uiChoose:(id)s { (void)s; [self emit:DF_EV_UI_CHOOSE_FILE detail:@""]; }
- (void)uiTogglePause:(id)s { (void)s; [self emit:DF_EV_TRAY_TOGGLE_PAUSE detail:@""]; }
- (void)uiToggleFit:(id)s { (void)s; [self emit:DF_EV_UI_TOGGLE_FIT detail:@""]; }
- (void)uiTogglePauseApp:(id)s { (void)s; [self emit:DF_EV_UI_TOGGLE_PAUSE_APP detail:@""]; }
- (void)uiTogglePauseLock:(id)s { (void)s; [self emit:DF_EV_UI_TOGGLE_PAUSE_LOCK detail:@""]; }
- (void)uiToggleLogin:(id)s { (void)s; [self emit:DF_EV_UI_TOGGLE_LOGIN detail:@""]; }
- (void)uiClearHistory:(id)s { (void)s; [self emit:DF_EV_UI_CLEAR_HISTORY detail:@""]; }

- (BOOL)windowShouldClose:(NSWindow *)sender {
    if (sender == self.uiWindow) {
        [sender orderOut:nil];
        return NO;
    }
    return YES;
}

- (NSScreen *)findScreen:(NSString *)monitorName {
    if (monitorName && monitorName.length > 0) {
        for (NSScreen *s in [NSScreen screens]) {
            if ([s.localizedName isEqualToString:monitorName]) {
                return s;
            }
        }
    }
    return [NSScreen mainScreen] ?: [[NSScreen screens] firstObject];
}

- (int)attachDesktop:(NSString *)monitorName error:(char *)errBuf len:(int)errLen {
    NSScreen *scr = [self findScreen:monitorName];
    if (!scr) {
        copy_cstr(errBuf, errLen, @"No display found.");
        return -1;
    }
    if (!self.desktopWindow) {
        self.desktopWindow = [[DfDesktopWindow alloc]
            initWithContentRect:scr.frame
                      styleMask:NSWindowStyleMaskBorderless
                        backing:NSBackingStoreBuffered
                          defer:NO];
        /* Keep strictly at kCGDesktopWindowLevel (above OS wallpaper, below Finder desktop
         * icons and all app windows). Never hide on deactivate or Hide Others. */
        self.desktopWindow.level = kCGDesktopWindowLevel;
        self.desktopWindow.ignoresMouseEvents = YES;
        self.desktopWindow.opaque = YES;
        self.desktopWindow.hasShadow = NO;
        self.desktopWindow.hidesOnDeactivate = NO;
        self.desktopWindow.canHide = NO;
        self.desktopWindow.releasedWhenClosed = NO;
        self.desktopWindow.backgroundColor = [NSColor blackColor];
        /* Canonical AppKit flags for desktop-pinned wallpaper window across Spaces/Expose. */
        self.desktopWindow.collectionBehavior =
            NSWindowCollectionBehaviorCanJoinAllSpaces |
            NSWindowCollectionBehaviorStationary |
            NSWindowCollectionBehaviorIgnoresCycle;

        CALayer *root = [CALayer layer];
        root.frame = self.desktopWindow.contentView.bounds;
        root.backgroundColor = CGColorGetConstantColor(kCGColorBlack);
        self.desktopWindow.contentView.layer = root;
        self.desktopWindow.contentView.wantsLayer = YES;

        self.stillLayer = [CALayer layer];
        self.stillLayer.frame = root.bounds;
        self.stillLayer.contentsGravity = self.fitFill ? kCAGravityResizeAspectFill : kCAGravityResizeAspect;
        [root addSublayer:self.stillLayer];

        self.playerLayer = [AVPlayerLayer playerLayerWithPlayer:nil];
        self.playerLayer.frame = root.bounds;
        self.playerLayer.hidden = YES; /* Keep stillLayer visible until readyForDisplay == YES */
        self.playerLayer.videoGravity = self.fitFill ? AVLayerVideoGravityResizeAspectFill : AVLayerVideoGravityResizeAspect;
        [root addSublayer:self.playerLayer];

        [self startObservingPlayerLayer];
        [self.desktopWindow orderBack:nil];
        [self logEvent:@"attach_desktop" detail:NSStringFromRect(scr.frame)];
    } else {
        [self.desktopWindow setFrame:scr.frame display:YES];
        [self ensureDesktopWindowVisibleForReason:@"reattach"];
    }
    return 0;
}

- (void)buildPlayerAtPosition:(double)posSec {
    if (!self.currentPath) return;
    self.playerGeneration += 1;
    uint64_t myGen = self.playerGeneration;

    /* Hide playerLayer immediately (no implicit animation) so stillLayer stays visible
     * until the new player finishes seeking AND readyForDisplay becomes YES. */
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    self.playerLayer.hidden = YES;
    [CATransaction commit];

    NSURL *url = [NSURL fileURLWithPath:self.currentPath];
    AVURLAsset *asset = [AVURLAsset URLAssetWithURL:url options:nil];
    AVPlayerItem *templateItem = [AVPlayerItem playerItemWithAsset:asset];

    CMTime dur = templateItem.asset.duration;
    double durSec = CMTIME_IS_NUMERIC(dur) ? CMTimeGetSeconds(dur) : self.durationSec;
    self.durationSec = durSec;

    CMTime start = CMTimeMakeWithSeconds(MAX(0.0, self.trimStart), 600);
    CMTimeRange loopRange = kCMTimeRangeInvalid;
    if (self.trimEnd > self.trimStart + 0.1 && durSec > 0.1) {
        double endClamped = MIN(self.trimEnd, durSec);
        loopRange = CMTimeRangeFromTimeToTime(start, CMTimeMakeWithSeconds(endClamped, 600));
    } else if (self.trimStart > 0.05 && durSec > self.trimStart + 0.1) {
        loopRange = CMTimeRangeFromTimeToTime(start, dur);
    }

    self.player = [[AVQueuePlayer alloc] init];
    self.player.muted = YES;
    self.player.actionAtItemEnd = AVPlayerActionAtItemEndNone;
    self.player.preventsDisplaySleepDuringVideoPlayback = NO;

    if (CMTIMERANGE_IS_VALID(loopRange)) {
        self.looper = [AVPlayerLooper playerLooperWithPlayer:self.player templateItem:templateItem timeRange:loopRange];
    } else {
        self.looper = [AVPlayerLooper playerLooperWithPlayer:self.player templateItem:templateItem];
    }

    self.playerLayer.videoGravity = self.fitFill ? AVLayerVideoGravityResizeAspectFill : AVLayerVideoGravityResizeAspect;
    self.playerLayer.player = self.player;
    self.unloaded = NO;
    self.awaitingReveal = !self.paused;
    self.playerSeekReady = (posSec <= 0.05);

    if (posSec > 0.05) {
        CMTime seekT = CMTimeMakeWithSeconds(posSec, 600);
        __weak DfController *weakSelf = self;
        [self.player seekToTime:seekT
                toleranceBefore:kCMTimeZero
                 toleranceAfter:kCMTimeZero
              completionHandler:^(BOOL finished) {
            dispatch_async(dispatch_get_main_queue(), ^{
                DfController *strong = weakSelf;
                if (!strong || myGen != strong.playerGeneration) return;
                if (!finished) {
                    [strong logEvent:@"seek_cancelled" detail:@"stale_or_interrupted"];
                    return;
                }
                strong.playerSeekReady = YES;
                [strong revealPlayerIfReadyForGeneration:myGen];
            });
        }];
    }

    if (!self.paused) {
        self.lastResumeStart = CFAbsoluteTimeGetCurrent();
        [self.player play];
        [self logEvent:@"player_built_play" detail:[NSString stringWithFormat:@"pos=%.2f", posSec]];
        [self revealPlayerIfReadyForGeneration:myGen];
    } else {
        [self logEvent:@"player_built_paused" detail:[NSString stringWithFormat:@"pos=%.2f", posSec]];
    }
}

- (void)releasePlayerKeepStill:(BOOL)keepStill {
    /* Advance generation first so any in-flight seek/KVO callbacks become stale no-ops. */
    self.playerGeneration += 1;
    self.awaitingReveal = NO;
    self.playerSeekReady = NO;

    double savePos = self.savedPositionSec;
    if (self.player) {
        CMTime ct = self.player.currentTime;
        if (CMTIME_IS_NUMERIC(ct)) {
            savePos = MAX(0.0, CMTimeGetSeconds(ct));
            self.savedPositionSec = savePos;
        }
    }

    /* Keep the existing stillLayer visible before hiding/detaching AVPlayerLayer so there
     * is never a black frame on unload. If no still exists yet, kick off an async capture
     * without ever blocking the main thread. */
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    self.playerLayer.hidden = YES;
    [CATransaction commit];

    if (keepStill && self.currentPath && (!self.hasStill || fabs(self.stillTimestampSec - savePos) > 0.25)) {
        [self captureStillAsyncAtTime:savePos path:self.currentPath];
    }

    if (self.player) {
        [self.player pause];
        if (self.looper) {
            [self.looper disableLooping];
            self.looper = nil;
        }
        self.playerLayer.player = nil;
        [self.player removeAllItems];
        self.player = nil;
    }

    self.unloaded = (self.currentPath != nil);
    [self logEvent:@"release_player" detail:(keepStill ? @"keep_still" : @"clear")];
}

@end

int df_mac_init(DfEventCallback cb, void *ctx, int quiet) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        g_ctrl = [[DfController alloc] init];
        g_ctrl.callback = cb;
        g_ctrl.callbackCtx = ctx;
        g_ctrl.fitFill = YES;
        g_ctrl.isStartingQuiet = (quiet != 0);
        NSApp.delegate = g_ctrl;
        [g_ctrl setupObservers];
        [g_ctrl setupStatusItem];
        if (!quiet) {
            [g_ctrl buildControlWindow];
            [g_ctrl.uiWindow makeKeyAndOrderFront:nil];
            [NSApp activateIgnoringOtherApps:YES];
        }
        return 0;
    }
}

void df_mac_run_loop(void) {
    @autoreleasepool {
        [NSApp run];
    }
}

void df_mac_shutdown(void) {
    @autoreleasepool {
        if (!g_ctrl) return;
        dispatch_async(dispatch_get_main_queue(), ^{
            df_mac_cancel_unload_timer();
            [g_ctrl cancelPendingStillCapture];
            [g_ctrl releasePlayerKeepStill:NO];
            [g_ctrl removeObservers];
            g_ctrl.stillLayer.contents = nil;
            g_ctrl.hasStill = NO;
            if (g_ctrl.desktopWindow) {
                [g_ctrl.desktopWindow close];
                g_ctrl.desktopWindow = nil;
            }
            if (g_ctrl.statusItem) {
                [[NSStatusBar systemStatusBar] removeStatusItem:g_ctrl.statusItem];
                g_ctrl.statusItem = nil;
            }
            [g_ctrl logEvent:@"shutdown" detail:@"clean"];
            [NSApp terminate:nil];
        });
    }
}

int df_mac_attach_desktop(const char *monitor_name, char *err_buf, int err_len) {
    @autoreleasepool {
        NSString *m = monitor_name ? [NSString stringWithUTF8String:monitor_name] : nil;
        __block int rc = -1;
        void (^work)(void) = ^{
            rc = [g_ctrl attachDesktop:m error:err_buf len:err_len];
        };
        if ([NSThread isMainThread]) work(); else dispatch_sync(dispatch_get_main_queue(), work);
        return rc;
    }
}

void df_mac_detach_desktop(void) {
    @autoreleasepool {
        if (!g_ctrl) return;
        dispatch_async(dispatch_get_main_queue(), ^{
            [g_ctrl cancelPendingStillCapture];
            [g_ctrl releasePlayerKeepStill:NO];
            if (g_ctrl.desktopWindow) {
                [g_ctrl.desktopWindow orderOut:nil];
            }
        });
    }
}

int df_mac_probe(const char *path, DfMacProbeResult *out) {
    if (!path || !out) return -1;
    memset(out, 0, sizeof(*out));
    @autoreleasepool {
        NSString *nsPath = [NSString stringWithUTF8String:path];
        NSURL *url = [NSURL fileURLWithPath:nsPath];
        AVURLAsset *asset = [AVURLAsset URLAssetWithURL:url options:nil];
        if (!asset.isReadable) {
            copy_cstr(out->error, sizeof(out->error), @"File is unreadable or unsupported by AVFoundation.");
            return -1;
        }
        if (asset.hasProtectedContent) {
            out->encrypted = 1;
            copy_cstr(out->error, sizeof(out->error), @"Video contains DRM/protected content and cannot be played.");
            return -2;
        }
        NSArray<AVAssetTrack *> *tracks = [asset tracksWithMediaType:AVMediaTypeVideo];
        if (tracks.count == 0) {
            copy_cstr(out->error, sizeof(out->error), @"File contains no readable video track.");
            return -3;
        }
        AVAssetTrack *vt = tracks.firstObject;
        CGSize sz = vt.naturalSize;
        CGAffineTransform tx = vt.preferredTransform;
        CGSize applied = CGSizeApplyAffineTransform(sz, tx);
        out->width = (int)llround(fabs(applied.width));
        out->height = (int)llround(fabs(applied.height));
        out->fps = vt.nominalFrameRate > 0.1 ? vt.nominalFrameRate : 30.0;
        CMTime d = asset.duration;
        out->duration_sec = CMTIME_IS_NUMERIC(d) ? CMTimeGetSeconds(d) : 0.0;
        out->hw_supported = 1;
        copy_cstr(out->codec, sizeof(out->codec), @"avfoundation");
        out->ok = 1;
        return 0;
    }
}

int df_mac_load_video(const char *path, double trim_start, double trim_end, int fit_fill) {
    if (!path || !g_ctrl) return -1;
    NSString *p = [NSString stringWithUTF8String:path];
    dispatch_async(dispatch_get_main_queue(), ^{
        [g_ctrl cancelPendingStillCapture];
        [g_ctrl releasePlayerKeepStill:NO];
        g_ctrl.currentPath = p;
        g_ctrl.trimStart = MAX(0.0, trim_start);
        g_ctrl.trimEnd = trim_end;
        g_ctrl.fitFill = (fit_fill != 0);
        g_ctrl.savedPositionSec = MAX(0.0, trim_start);
        g_ctrl.hasStill = NO;
        g_ctrl.stillPath = nil;
        [CATransaction begin];
        [CATransaction setDisableActions:YES];
        g_ctrl.stillLayer.contents = nil;
        g_ctrl.playerLayer.hidden = YES;
        [CATransaction commit];

        /* Pre-warm one RAM-bounded still asynchronously so the first pause/unload
         * already has a frame staged without blocking the main thread. */
        [g_ctrl captureStillAsyncAtTime:g_ctrl.savedPositionSec path:p];
        [g_ctrl buildPlayerAtPosition:g_ctrl.savedPositionSec];
    });
    return 0;
}

void df_mac_set_fit_mode(int fit_fill) {
    if (!g_ctrl) return;
    dispatch_async(dispatch_get_main_queue(), ^{
        g_ctrl.fitFill = (fit_fill != 0);
        [CATransaction begin];
        [CATransaction setDisableActions:YES];
        g_ctrl.playerLayer.videoGravity = g_ctrl.fitFill ? AVLayerVideoGravityResizeAspectFill : AVLayerVideoGravityResizeAspect;
        g_ctrl.stillLayer.contentsGravity = g_ctrl.fitFill ? kCAGravityResizeAspectFill : kCAGravityResizeAspect;
        [CATransaction commit];
    });
}

void df_mac_set_paused(int paused) {
    if (!g_ctrl) return;
    dispatch_async(dispatch_get_main_queue(), ^{
        BOOL wantPaused = (paused != 0);
        if (wantPaused == g_ctrl.paused) {
            return;
        }
        g_ctrl.paused = wantPaused;
        if (g_ctrl.paused) {
            g_ctrl.awaitingReveal = NO;
            if (g_ctrl.player) {
                CMTime ct = g_ctrl.player.currentTime;
                if (CMTIME_IS_NUMERIC(ct)) {
                    g_ctrl.savedPositionSec = MAX(0.0, CMTimeGetSeconds(ct));
                }
                [g_ctrl.player pause];
                /* Stage a fresh async still matching the paused frame so a later 10s unload
                 * never blanks or extracts synchronously on the main thread. */
                if (g_ctrl.currentPath) {
                    [g_ctrl captureStillAsyncAtTime:g_ctrl.savedPositionSec path:g_ctrl.currentPath];
                }
            }
            [g_ctrl logEvent:@"paused" detail:@"keep_frame"];
        } else {
            BOOL wasCold = (!g_ctrl.player && g_ctrl.currentPath != nil);
            g_ctrl.lastResumeStart = CFAbsoluteTimeGetCurrent();
            g_ctrl.awaitingReveal = YES;
            if (wasCold) {
                /* Cold resume after idle unload: keep stillLayer visible until seek + readyForDisplay. */
                [g_ctrl buildPlayerAtPosition:g_ctrl.savedPositionSec];
            } else if (g_ctrl.player) {
                g_ctrl.playerSeekReady = YES;
                [g_ctrl.player play];
                [g_ctrl revealPlayerIfReadyForGeneration:g_ctrl.playerGeneration];
            }
            [g_ctrl logEvent:@"resume_requested" detail:(wasCold ? @"cold" : @"warm")];
        }
        g_ctrl.pauseMenuItem.title = g_ctrl.paused ? @"Resume" : @"Pause";
    });
}

void df_mac_release_memory(void) {
    if (!g_ctrl) return;
    dispatch_async(dispatch_get_main_queue(), ^{
        [g_ctrl releasePlayerKeepStill:YES];
    });
}

void df_mac_stop(void) {
    if (!g_ctrl) return;
    dispatch_async(dispatch_get_main_queue(), ^{
        [g_ctrl cancelPendingStillCapture];
        [g_ctrl releasePlayerKeepStill:NO];
        g_ctrl.currentPath = nil;
        g_ctrl.stillPath = nil;
        g_ctrl.hasStill = NO;
        g_ctrl.savedPositionSec = 0.0;
        [CATransaction begin];
        [CATransaction setDisableActions:YES];
        g_ctrl.stillLayer.contents = nil;
        [CATransaction commit];
        g_ctrl.unloaded = NO;
    });
}

void df_mac_get_metrics(DfMacMetrics *out) {
    if (!out) return;
    memset(out, 0, sizeof(*out));
    if (!g_ctrl) return;
    out->active = (g_ctrl.currentPath != nil);
    out->playing = (g_ctrl.player != nil && !g_ctrl.paused);
    out->paused = g_ctrl.paused;
    out->unloaded = g_ctrl.unloaded;
    out->hw_accel = 1;
    out->source_width = g_ctrl.sourceW;
    out->source_height = g_ctrl.sourceH;
    out->source_fps = g_ctrl.sourceFps;
    out->duration_sec = g_ctrl.durationSec;
    out->position_sec = g_ctrl.savedPositionSec;
    out->last_resume_ms = g_ctrl.lastResumeMs;
    out->loop_count = g_ctrl.loopCount;
    copy_cstr(out->decoder_name, sizeof(out->decoder_name), @"AVFoundation (VideoToolbox)");
}

void df_mac_schedule_unload_timer(uint32_t delay_ms) {
    if (!g_ctrl) return;
    dispatch_async(dispatch_get_main_queue(), ^{
        [g_ctrl.unloadTimer invalidate];
        NSTimeInterval sec = (double)delay_ms / 1000.0;
        g_ctrl.unloadTimer = [NSTimer scheduledTimerWithTimeInterval:sec
                                                             repeats:NO
                                                               block:^(NSTimer * _Nonnull t) {
            (void)t;
            [g_ctrl emit:DF_EV_UNLOAD_TIMER_FIRED detail:@""];
        }];
    });
}

void df_mac_cancel_unload_timer(void) {
    if (!g_ctrl) return;
    dispatch_async(dispatch_get_main_queue(), ^{
        [g_ctrl.unloadTimer invalidate];
        g_ctrl.unloadTimer = nil;
    });
}

int df_mac_login_is_enabled(void) {
    if (@available(macOS 13.0, *)) {
        return ([SMAppService mainAppService].status == SMAppServiceStatusEnabled) ? 1 : 0;
    }
    return 0;
}

int df_mac_login_set_enabled(int enabled, char *err_buf, int err_len) {
    if (@available(macOS 13.0, *)) {
        NSError *err = nil;
        BOOL ok = enabled
            ? [[SMAppService mainAppService] registerAndReturnError:&err]
            : [[SMAppService mainAppService] unregisterAndReturnError:&err];
        if (!ok) {
            copy_cstr(err_buf, err_len, err.localizedDescription ?: @"SMAppService update failed.");
            return -1;
        }
        return 0;
    }
    copy_cstr(err_buf, err_len, @"SMAppService requires macOS 13 or later.");
    return -1;
}

int df_mac_pick_video_file(char *out_path, int out_len) {
    if (!out_path || out_len <= 0) return -1;
    __block int rc = -1;
    void (^work)(void) = ^{
        NSOpenPanel *panel = [NSOpenPanel openPanel];
        panel.canChooseFiles = YES;
        panel.canChooseDirectories = NO;
        panel.allowsMultipleSelection = NO;
        if (@available(macOS 12.0, *)) {
            panel.allowedContentTypes = @[ UTTypeMovie, UTTypeVideo ];
        }
        if ([panel runModal] == NSModalResponseOK && panel.URL.path) {
            copy_cstr(out_path, out_len, panel.URL.path);
            rc = 0;
        }
    };
    if ([NSThread isMainThread]) work(); else dispatch_sync(dispatch_get_main_queue(), work);
    return rc;
}

void df_mac_show_ui(const char *status_line, const char *video_name, int paused, int fit_fill, int pause_app, int pause_lock, int login_on) {
    if (!g_ctrl) return;
    NSString *st = status_line ? [NSString stringWithUTF8String:status_line] : @"";
    NSString *vn = video_name ? [NSString stringWithUTF8String:video_name] : @"No wallpaper applied";
    dispatch_async(dispatch_get_main_queue(), ^{
        [g_ctrl buildControlWindow];
        g_ctrl.statusLabel.stringValue = st;
        g_ctrl.fileLabel.stringValue = vn;
        g_ctrl.pauseButton.title = paused ? @"Resume" : @"Pause";
        g_ctrl.fitButton.title = fit_fill ? @"Fill" : @"Fit";
        g_ctrl.pauseAppSwitch.state = pause_app ? NSControlStateValueOn : NSControlStateValueOff;
        g_ctrl.pauseLockSwitch.state = pause_lock ? NSControlStateValueOn : NSControlStateValueOff;
        g_ctrl.loginSwitch.state = login_on ? NSControlStateValueOn : NSControlStateValueOff;
        [g_ctrl.uiWindow makeKeyAndOrderFront:nil];
        [NSApp activateIgnoringOtherApps:YES];
    });
}

void df_mac_update_status(const char *status_line, int paused) {
    if (!g_ctrl) return;
    NSString *st = status_line ? [NSString stringWithUTF8String:status_line] : @"";
    dispatch_async(dispatch_get_main_queue(), ^{
        if (g_ctrl.statusLabel) g_ctrl.statusLabel.stringValue = st;
        if (g_ctrl.pauseButton) g_ctrl.pauseButton.title = paused ? @"Resume" : @"Pause";
        if (g_ctrl.pauseMenuItem) g_ctrl.pauseMenuItem.title = paused ? @"Resume" : @"Pause";
    });
}

double df_mac_process_rss_mb(void) {
    mach_task_basic_info_data_t info;
    mach_msg_type_number_t count = MACH_TASK_BASIC_INFO_COUNT;
    if (task_info(mach_task_self(), MACH_TASK_BASIC_INFO, (task_info_t)&info, &count) == KERN_SUCCESS) {
        return (double)info.resident_size / (1024.0 * 1024.0);
    }
    return 0.0;
}
