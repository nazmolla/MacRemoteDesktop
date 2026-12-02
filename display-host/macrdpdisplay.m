// macrdpdisplay: owns ONE virtual display for its whole life, driven by Viga over stdin.
//
//   create <serial> <pixW> <pixH> <scale 1|2>  -> ok <id> <ptW> <ptH> <pixW> <pixH> | err <msg>
//   mode <pixW> <pixH> <scale 1|2>             -> same, or "err needs-replace"
//   quit (or end of input)                      -> removes the display and exits
//
// Why a separate process: a second CGVirtualDisplay created in the same process never comes
// online, and an explicit mode selection freezes a display's mode list for the life of the
// process. A fresh process per display avoids both (docs/research/2026-10-01-virtual-display-
// stability.md, spikes/displayhost).
//
// Every create / mode / destroy runs under a per-user lock and holds it until WindowServer has
// stopped reconfiguring: overlapping display changes have aborted WindowServer.
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#include <fcntl.h>
#include <signal.h>
#include <sys/file.h>
#include <unistd.h>

@interface CGVirtualDisplayDescriptor : NSObject
@property(retain, nonatomic) dispatch_queue_t queue;
@property(retain, nonatomic) NSString *name;
@property(nonatomic) unsigned int maxPixelsWide, maxPixelsHigh, productID, vendorID, serialNum;
@property(nonatomic) CGSize sizeInMillimeters;
@property(nonatomic) CGPoint redPrimary, greenPrimary, bluePrimary, whitePoint;
@end
@interface CGVirtualDisplayMode : NSObject
- (instancetype)initWithWidth:(unsigned int)w height:(unsigned int)h refreshRate:(double)r;
@end
@interface CGVirtualDisplaySettings : NSObject
@property(retain, nonatomic) NSArray *modes;
@property(nonatomic) unsigned int hiDPI;
@end
@interface CGVirtualDisplay : NSObject
- (instancetype)initWithDescriptor:(CGVirtualDisplayDescriptor *)d;
- (BOOL)applySettings:(CGVirtualDisplaySettings *)s;
@property(readonly, nonatomic) unsigned int displayID;
@end

// "macr", the same identity the in-process display uses.
static const unsigned kVendor = 0x6D616372, kProduct = 0x6D616372;

static CGVirtualDisplay *gDisplay;
static NSString *gName = @"Viga";
static unsigned gSerial;
static int gLockFd = -1;
// Set once a mode was selected explicitly; that freezes the mode list, so later re-modes
// must go through a fresh host.
static int gPinned;
// Last hiDPI argument passed to registerMode() (-1 = nothing registered yet, 0 = 1x,
// 1 = HiDPI), or 1 when an explicit Retina mode is selected. Needed because the creator
// process often sees CGDisplayCopyDisplayMode == NULL and CGDisplayPixelsWide/High report
// points on Retina modes.
static int gLastHiDPI = -1;

static void reply(NSString *s) {
  printf("%s\n", s.UTF8String);
  fflush(stdout);
}

// Let CoreGraphics process display-change notifications between polls.
static void pump(void) { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.02, false); }

static BOOL currentIs(CGDirectDisplayID did, unsigned ptw, unsigned pw, unsigned out[4]) {
  CGDisplayModeRef m = CGDisplayCopyDisplayMode(did);
  if (!m) return NO;
  out[0] = (unsigned)CGDisplayModeGetWidth(m);
  out[1] = (unsigned)CGDisplayModeGetHeight(m);
  out[2] = (unsigned)CGDisplayModeGetPixelWidth(m);
  out[3] = (unsigned)CGDisplayModeGetPixelHeight(m);
  CGDisplayModeRelease(m);
  return out[0] == ptw && out[2] == pw;
}

// The process that creates a display can be left with an empty mode cache for it
// (CGDisplayCopyDisplayMode returns NULL while other processes see the mode). When
// WindowServer does return a mode, verify backing pixels directly; otherwise fall back
// to bounds/pixels, which report points on Retina, so only accept that fallback when
// the only registered mode is 1x (gLastHiDPI == 0).
static BOOL readableOneXIs(CGDirectDisplayID did, unsigned pw, unsigned ph, unsigned cur[4]) {
  CGDisplayModeRef m = CGDisplayCopyDisplayMode(did);
  if (!m) return NO;
  cur[0] = (unsigned)CGDisplayModeGetWidth(m);
  cur[1] = (unsigned)CGDisplayModeGetHeight(m);
  cur[2] = (unsigned)CGDisplayModeGetPixelWidth(m);
  cur[3] = (unsigned)CGDisplayModeGetPixelHeight(m);
  CGDisplayModeRelease(m);
  return cur[0] == pw && cur[1] == ph && cur[2] == pw && cur[3] == ph;
}

static BOOL oneXIs(CGDirectDisplayID did, unsigned pw, unsigned ph, unsigned cur[4]) {
  CGDisplayModeRef m = CGDisplayCopyDisplayMode(did);
  if (m) {
    cur[0] = (unsigned)CGDisplayModeGetWidth(m);
    cur[1] = (unsigned)CGDisplayModeGetHeight(m);
    cur[2] = (unsigned)CGDisplayModeGetPixelWidth(m);
    cur[3] = (unsigned)CGDisplayModeGetPixelHeight(m);
    CGDisplayModeRelease(m);
    return cur[0] == pw && cur[1] == ph && cur[2] == pw && cur[3] == ph;
  }
  CGRect b = CGDisplayBounds(did);
  cur[0] = (unsigned)b.size.width;
  cur[1] = (unsigned)b.size.height;
  cur[2] = (unsigned)CGDisplayPixelsWide(did);
  cur[3] = (unsigned)CGDisplayPixelsHigh(did);
  if (gLastHiDPI != 0) return NO;
  return cur[0] == pw && cur[1] == ph && cur[2] == pw && cur[3] == ph;
}

static BOOL waitOneX(CGDirectDisplayID did, unsigned pw, unsigned ph, double seconds, unsigned cur[4]) {
  CFAbsoluteTime end = CFAbsoluteTimeGetCurrent() + seconds;
  do {
    if (oneXIs(did, pw, ph, cur)) return YES;
    pump();
  } while (CFAbsoluteTimeGetCurrent() < end);
  return oneXIs(did, pw, ph, cur);
}

static NSString *okReply(CGDirectDisplayID did, const unsigned cur[4]) {
  return [NSString stringWithFormat:@"ok %u %u %u %u %u", did, cur[0], cur[1], cur[2], cur[3]];
}

static CGDisplayModeRef findMode(CGDirectDisplayID did, unsigned ptw, unsigned pth, unsigned pw) {
  NSDictionary *o = @{(__bridge id)kCGDisplayShowDuplicateLowResolutionModes : @YES};
  NSArray *ms = CFBridgingRelease(CGDisplayCopyAllDisplayModes(did, (__bridge CFDictionaryRef)o));
  for (id m in ms) {
    CGDisplayModeRef r = (__bridge CGDisplayModeRef)m;
    if (CGDisplayModeGetWidth(r) == ptw && CGDisplayModeGetHeight(r) == pth &&
        CGDisplayModeGetPixelWidth(r) == pw && CGDisplayModeIsUsableForDesktopGUI(r))
      return CGDisplayModeRetain(r);
  }
  return NULL;
}

static BOOL registerMode(unsigned ptw, unsigned pth, int hidpi) {
  gLastHiDPI = hidpi ? 1 : 0;
  CGVirtualDisplaySettings *s = [[CGVirtualDisplaySettings alloc] init];
  s.hiDPI = hidpi ? 1 : 0;
  s.modes = @[ [[CGVirtualDisplayMode alloc] initWithWidth:ptw height:pth refreshRate:60] ];
  return [gDisplay applySettings:s];
}

// Wait up to `seconds` for the wanted mode to become current on its own.
static BOOL waitCurrent(CGDirectDisplayID did, unsigned ptw, unsigned pw, double seconds, unsigned cur[4]) {
  CFAbsoluteTime end = CFAbsoluteTimeGetCurrent() + seconds;
  do {
    if (currentIs(did, ptw, pw, cur)) return YES;
    pump();
  } while (CFAbsoluteTimeGetCurrent() < end);
  return currentIs(did, ptw, pw, cur);
}

// 1×: register the single mode and let it become current by itself, re-registering once
// (a 1× registration right after a Retina request can be ignored). Never selects explicitly,
// matching the in-process display that works today.
// Retina: register with hiDPI=1; if WindowServer's choice is not the Retina variant, select it
// explicitly. That pins this host: later re-modes answer "err needs-replace".
static NSString *commit(unsigned pw, unsigned ph, unsigned scale) {
  if (scale != 1 && scale != 2) return @"err scale must be 1 or 2";
  if (pw == 0 || ph == 0 || pw > 8192 || ph > 8192) return @"err pixel size out of range";
  if ((pw % scale) || (ph % scale)) return @"err pixel size not divisible by scale";
  unsigned ptw = pw / scale, pth = ph / scale, cur[4] = {0};
  CGDirectDisplayID did = gDisplay.displayID;
  // A pinned host can't change mode, but asking for the mode it is already in is
  // not a change: answer it, or a same-size reconnect would rebuild the display.
  if (gPinned) {
    if (scale == 1 ? readableOneXIs(did, pw, ph, cur) : currentIs(did, ptw, pw, cur))
      return okReply(did, cur);
    return @"err needs-replace";
  }

  if (scale == 1) {
    if (oneXIs(did, pw, ph, cur)) return okReply(did, cur);
    if (gLastHiDPI == 1) {
      // Possibly Retina. When this process can't read its own mode, a 1x registration at
      // the same point size cannot be verified from CGDisplayBounds/Pixels: let a fresh
      // host handle it.
      CGRect before = CGDisplayBounds(did);
      CGDisplayModeRef readable = CGDisplayCopyDisplayMode(did);
      if (readable) CGDisplayModeRelease(readable);
      if (!readable && (unsigned)before.size.width == pw && (unsigned)before.size.height == ph)
        return @"err needs-replace";
    }
    // If the switch fails the display may still be at Retina: keep treating it as
    // possibly Retina so a later 1x request at its point size can't falsely match.
    int prevHiDPI = gLastHiDPI;
    for (int attempt = 0; attempt < 2; attempt++) {
      if (!registerMode(ptw, pth, 0)) {
        if (prevHiDPI == 1) gLastHiDPI = 1;
        return @"err applySettings rejected";
      }
      if (waitOneX(did, pw, ph, 3.0, cur)) return okReply(did, cur);
    }
    if (prevHiDPI == 1) gLastHiDPI = 1;
    CGDirectDisplayID ids[32];
    uint32_t n = 0;
    CGGetOnlineDisplayList(32, ids, &n);
    CGRect b = CGDisplayBounds(did);
    return [NSString stringWithFormat:@"err %ux%u did not become current (current %ux%u@%ux%u; "
                                      @"id %u online=%d active=%d bounds %.0fx%.0f; %u online)",
                                      ptw, pth, cur[0], cur[1], cur[2], cur[3], did,
                                      CGDisplayIsOnline(did), CGDisplayIsActive(did),
                                      b.size.width, b.size.height, n];
  }

  if (currentIs(did, ptw, pw, cur)) return okReply(did, cur);
  if (!registerMode(ptw, pth, 1)) return @"err applySettings rejected";
  if (waitCurrent(did, ptw, pw, 2.0, cur)) return okReply(did, cur);
  CGDisplayModeRef want = NULL;
  for (int i = 0; i < 100 && !want; i++) {
    want = findMode(did, ptw, pth, pw);
    if (!want) pump();
  }
  if (!want) return [NSString stringWithFormat:@"err %ux%u@2x not published", ptw, pth];
  fprintf(stderr, "Retina %ux%u was not WindowServer's default; selecting it\n", ptw, pth);
  CGDisplayConfigRef cfg = NULL;
  CGError e = CGBeginDisplayConfiguration(&cfg);
  if (e == kCGErrorSuccess) {
    CGConfigureDisplayWithDisplayMode(cfg, did, want, NULL);
    e = CGCompleteDisplayConfiguration(cfg, kCGConfigureForAppOnly);
  }
  CGDisplayModeRelease(want);
  gPinned = 1;
  gLastHiDPI = 1;
  if (e != kCGErrorSuccess) return @"err needs-replace";
  if (waitCurrent(did, ptw, pw, 3.0, cur)) return okReply(did, cur);
  return @"err needs-replace";
}

static void lockAll(void) {
  if (gLockFd < 0) {
    char dir[1024];
    size_t n = confstr(_CS_DARWIN_USER_TEMP_DIR, dir, sizeof dir);
    NSString *base = (n > 0 && n <= sizeof dir) ? @(dir) : NSTemporaryDirectory();
    NSString *path = [base stringByAppendingPathComponent:@"viga-displayhost.lock"];
    gLockFd = open(path.fileSystemRepresentation, O_CREAT | O_RDWR | O_CLOEXEC, 0600);
  }
  if (gLockFd >= 0) flock(gLockFd, LOCK_EX);
}

static void unlockAll(void) {
  if (gLockFd >= 0) flock(gLockFd, LOCK_UN);
}

// Every online display's id, bounds and current mode.
// (Do NOT use CGDisplayRegisterReconfigurationCallback: registering it stops this process's
// own virtual display from ever coming online.)
static NSString *displaySignature(void) {
  CGDirectDisplayID ids[32];
  uint32_t n = 0;
  CGGetOnlineDisplayList(32, ids, &n);
  NSMutableString *sig = [NSMutableString string];
  for (uint32_t i = 0; i < n; i++) {
    CGRect b = CGDisplayBounds(ids[i]);
    CGDisplayModeRef m = CGDisplayCopyDisplayMode(ids[i]);
    [sig appendFormat:@"%u:%.0f,%.0f,%.0f,%.0f:%zu,%zu;", ids[i], b.origin.x, b.origin.y,
                      b.size.width, b.size.height, m ? CGDisplayModeGetPixelWidth(m) : 0,
                      m ? CGDisplayModeGetPixelHeight(m) : 0];
    if (m) CGDisplayModeRelease(m);
  }
  return sig;
}

// Wait until the display configuration has been unchanged for 250 ms (cap 5 s).
static void settle(void) {
  CFAbsoluteTime start = CFAbsoluteTimeGetCurrent(), stableSince = start;
  NSString *last = displaySignature();
  while (CFAbsoluteTimeGetCurrent() - start < 5.0) {
    @autoreleasepool {
      pump();
      NSString *now = displaySignature();
      if (![now isEqualToString:last]) {
        last = now;
        stableSince = CFAbsoluteTimeGetCurrent();
      } else if (CFAbsoluteTimeGetCurrent() - stableSince >= 0.25) {
        return;
      }
    }
  }
  fprintf(stderr, "settle: still reconfiguring after 5 s\n");
}

static int identityOnline(unsigned serial) {
  CGDirectDisplayID ids[32];
  uint32_t n = 0;
  CGGetOnlineDisplayList(32, ids, &n);
  for (uint32_t i = 0; i < n; i++)
    if (CGDisplayVendorNumber(ids[i]) == kVendor && CGDisplayModelNumber(ids[i]) == kProduct &&
        CGDisplaySerialNumber(ids[i]) == serial)
      return 1;
  return 0;
}

static NSString *create(unsigned serial, unsigned pw, unsigned ph, unsigned scale) {
  if (gDisplay) return @"err display already exists (one per process)";
  CGVirtualDisplayDescriptor *d = [[CGVirtualDisplayDescriptor alloc] init];
  // Without a queue, display updates target the main run loop, which only `pump` drives.
  d.queue = dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0);
  d.name = gName;
  d.maxPixelsWide = 8192;
  d.maxPixelsHigh = 8192;
  d.sizeInMillimeters = CGSizeMake(600, 338);
  d.vendorID = kVendor;
  d.productID = kProduct;
  d.serialNum = serial;
  gSerial = serial;
  // sRGB primaries + D65 white: macOS colour-manages every app into sRGB for this display.
  d.redPrimary = CGPointMake(0.64, 0.33);
  d.greenPrimary = CGPointMake(0.30, 0.60);
  d.bluePrimary = CGPointMake(0.15, 0.06);
  d.whitePoint = CGPointMake(0.3127, 0.3290);
  // Do NOT settle() (or read any display mode) before creating the display: querying
  // modes first leaves this process unable to see its own display's modes, so Retina
  // could never be verified ("not published" while the display was at 2x; found in the
  // VM 2026-12-02). Viga waits for retiring displays to go offline before it starts a
  // helper (wait_for_retiring_displays), which is what keeps creates from overlapping.
  // A replaced host's display leaves asynchronously; the same identity is rejected until then.
  int waited = 0;
  CFAbsoluteTime leaveDeadline = CFAbsoluteTimeGetCurrent() + 5.0;
  for (; identityOnline(serial) && CFAbsoluteTimeGetCurrent() < leaveDeadline; waited++) pump();
  if (waited) fprintf(stderr, "waited %d polls for the previous display to leave\n", waited);
  for (int i = 0; i < 2 && !gDisplay; i++) {
    gDisplay = [[CGVirtualDisplay alloc] initWithDescriptor:d];
    if (!gDisplay) usleep(500000);
  }
  if (!gDisplay) return @"err descriptor rejected";
  usleep(300000);
  return commit(pw, ph, scale);
}

static NSString *locked(NSString * (^op)(void)) {
  lockAll();
  NSString *r = op();
  settle();
  unlockAll();
  return r;
}

static void destroy(void) {
  if (!gDisplay) return;
  lockAll();
  @autoreleasepool {
    gDisplay = nil;
  }
  gLastHiDPI = -1;
  // A pinned helper holds a kCGConfigureForAppOnly explicit mode configuration,
  // which only reverts when the CGS connection closes on process exit. Skip the
  // leave/settle waits and exit promptly so process exit releases both the CGS
  // connection and the flock; the next helper's create() settles under the lock.
  if (gPinned) return;
  CFAbsoluteTime deadline = CFAbsoluteTimeGetCurrent() + 5.0;
  while (identityOnline(gSerial) && CFAbsoluteTimeGetCurrent() < deadline) {
    @autoreleasepool {
      pump();
    }
  }
  @autoreleasepool {
    settle();
  }
  unlockAll();
}

int main(int argc, char **argv) {
  // One pool for the whole process, as before 2026-12-02: draining a pool per
  // command released objects CGVirtualDisplay still relied on, and fresh hosts
  // stopped publishing Retina modes (1718x1335@2x missed on a brand-new serial).
  @autoreleasepool {
    // If Viga dies mid-reply, finish the command and still remove the display under the lock.
    signal(SIGPIPE, SIG_IGN);
    if (argc > 1) gName = @(argv[1]);
    char line[256];
    while (fgets(line, sizeof line, stdin)) {
      unsigned a, b, c, d;
      if (sscanf(line, "create %u %u %u %u", &a, &b, &c, &d) == 4)
        reply(locked(^{ return create(a, b, c, d); }));
      else if (sscanf(line, "mode %u %u %u", &a, &b, &c) == 3)
        reply(gDisplay ? locked(^{ return commit(a, b, c); }) : @"err no display");
      else if (!strncmp(line, "quit", 4))
        break;
      else
        reply(@"err unknown command");
    }
    destroy();
  }
  return 0;
}
