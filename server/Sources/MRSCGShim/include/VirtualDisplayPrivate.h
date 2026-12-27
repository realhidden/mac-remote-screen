// Declarations for CoreGraphics' private virtual display classes, verified
// against the runtime method lists of this macOS build. Headers only: no
// @implementation, so nothing collides with the real classes inside
// CoreGraphics.framework — the ObjC runtime resolves them by name.

#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>

NS_ASSUME_NONNULL_BEGIN

@interface CGVirtualDisplayDescriptor : NSObject
@property (nonatomic, retain) dispatch_queue_t dispatchQueue;
@property (nonatomic, assign) CGSize sizeInMillimeters;
@property (nonatomic, assign) uint64_t maxPixelsWide;
@property (nonatomic, assign) uint64_t maxPixelsHigh;
@property (nonatomic, copy) NSString *serialNum;
@property (nonatomic, copy) NSString *name;
@property (nonatomic, assign) uint32_t productID;
@property (nonatomic, assign) uint32_t vendorID;
@end

@interface CGVirtualDisplayMode : NSObject
- (nullable instancetype)initWithWidth:(NSUInteger)width
                                height:(NSUInteger)height
                           refreshRate:(double)refreshRate;
@property (nonatomic, readonly) NSUInteger width;
@property (nonatomic, readonly) NSUInteger height;
@property (nonatomic, readonly) double refreshRate;
@end

@interface CGVirtualDisplaySettings : NSObject
@property (nonatomic, retain) NSArray *modes;
@property (nonatomic, assign) BOOL hiDPI;
@end

@interface CGVirtualDisplay : NSObject
- (nullable instancetype)initWithDescriptor:(CGVirtualDisplayDescriptor *)descriptor;
- (BOOL)applySettings:(CGVirtualDisplaySettings *)settings;
@property (nonatomic, readonly) CGDirectDisplayID displayID;
@property (nonatomic, readonly) NSArray *modes;
@property (nonatomic, copy, nullable) void (^terminationHandler)(void);
@end

NS_ASSUME_NONNULL_END
