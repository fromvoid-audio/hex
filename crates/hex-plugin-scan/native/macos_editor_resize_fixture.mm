// Exercise the SDK frame against a real AppKit content view without showing a window.
#include "macos_editor.hpp"
#include "macos_parameter_page.hpp"
#include "pluginterfaces/base/keycodes.h"
#include <cassert>
#include <thread>
#include <vector>

using namespace hex_instance;

// Observe the actual panel policy without ordering a window into the user's
// desktop or activating the test process.
@interface HexFixturePanel : NSPanel {
@public
    BOOL test_visible;
    int hides,shows;
    NSRect reported_frame;
}
@end
@implementation HexFixturePanel
- (NSRect)frame { return NSIsEmptyRect(reported_frame)?[super frame]:reported_frame; }
- (BOOL)isVisible { return test_visible; }
- (void)orderOut:(id)sender { (void)sender;test_visible=NO;++hides; }
- (void)orderFrontRegardless { test_visible=YES;++shows; }
@end

// Report the actual panel types without displaying either modal window.
@interface HexFixtureApp : HexVSTEditorApplication {
@public
    NSWindow* fixture_modal;
    int cancelled;
    NSWindow* click_target;
    bool panel_key_at_dispatch;
}
@end
@implementation HexFixtureApp
- (BOOL)isActive { return click_target || [super isActive]; }
- (void)sendEvent:(NSEvent*)event {
    if(click_target && [event type]==NSEventTypeLeftMouseDown && [event window]==click_target) {
        panel_key_at_dispatch=[editor_panel isKeyWindow];
        click_target=nil;
        return;
    }
    [super sendEvent:event];
}
- (NSWindow*)modalWindow { return fixture_modal ?: [super modalWindow]; }
- (void)stopModalWithCode:(NSModalResponse)response {
    if(!fixture_modal) {
        [super stopModalWithCode:response];
        return;
    }
    assert(response==NSModalResponseCancel);
    ++cancelled;
}
@end

static void check_modal_file_picker_cancellation() {
    auto* app=(HexFixtureApp*)NSApp;
    NSWindow* panels[]={[NSOpenPanel openPanel],[NSSavePanel savePanel]};
    for(auto* panel:panels) {
        assert(panel && ![panel isVisible]);
        app->fixture_modal=panel;
        const auto before=app->cancelled;
        for(auto kind:{TOGGLE_EDITOR,CLOSE_EDITOR,DETACH_EDITOR}) {
            assert(closes_open_editor(kind));
            ModalEditorRequest::cancel_file_picker(app);
        }
        assert(app->cancelled==before+3);
    }
    for(auto kind:{REOPEN_EDITOR,SEAL_EDITOR_EDITS,DETACH_EDITOR_WHEN_IDLE,EDITOR_VISIBILITY,READ_EDITOR_FRONTIER,SELECTED_PARAMETERS})
        assert(!closes_open_editor(kind));
    auto* other=[[NSPanel alloc] initWithContentRect:NSMakeRect(0,0,200,150)
        styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
    assert(other && ![other isVisible]);
    app->fixture_modal=other;
    ModalEditorRequest::cancel_file_picker(app);
    assert(app->cancelled==6);
    app->fixture_modal=nil;
    [other release];
}

static void check_modal_editor_observation() {
    std::atomic<bool> entered=false;
    int answered=0;
    auto observe=[&] {
        assert([NSThread isMainThread]);
        auto mode=CFRunLoopCopyCurrentMode(CFRunLoopGetMain());
        assert(mode && CFEqual(mode,(CFStringRef)NSModalPanelRunLoopMode));
        CFRelease(mode);
        check_modal_file_picker_cancellation();
        ++answered;
    };
    ModalEditorRequest observation(observe);
    assert(observation);
    auto* entered_ptr=&entered;
    auto enter=CFRunLoopObserverCreateWithHandler(kCFAllocatorDefault,kCFRunLoopEntry,false,0,
        ^(CFRunLoopObserverRef,CFRunLoopActivity) {
            entered_ptr->store(true,std::memory_order_release);
        });
    assert(enter);
    CFRunLoopAddObserver(CFRunLoopGetMain(),enter,(CFStringRef)NSModalPanelRunLoopMode);
    std::thread requester([&] {
        while(!entered.load(std::memory_order_acquire)) std::this_thread::yield();
        observation.notify();
    });
    // AppKit may service another source first. Wait for our own reply
    // within the same half-second budget before proceeding to window tests.
    const auto deadline=std::chrono::steady_clock::now()+std::chrono::milliseconds(500);
    auto result=kCFRunLoopRunTimedOut;
    while(!answered) {
        const std::chrono::duration<double> remaining=deadline-std::chrono::steady_clock::now();
        if(remaining.count()<=0) break;
        result=CFRunLoopRunInMode((CFStringRef)NSModalPanelRunLoopMode,remaining.count(),true);
        if(result!=kCFRunLoopRunHandledSource) break;
    }
    entered.store(true,std::memory_order_release); // Join even if mode entry failed.
    requester.join();
    CFRunLoopObserverInvalidate(enter);
    CFRelease(enter);
    assert(result==kCFRunLoopRunHandledSource && answered==1);
}

static void check_floating_panel() {
    auto* panel=[[HexFixturePanel alloc] initWithContentRect:NSMakeRect(0,0,320,240)
        styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
    assert(panel);
    EditorPanelVisibility::configure(panel);
    assert([panel isFloatingPanel] && [panel level]==NSFloatingWindowLevel && ![panel hidesOnDeactivate]);

    const auto editor=::getpid(),owner=::getppid();
    assert(is_editor_foreground_group(editor,editor,owner,nil));
    assert(is_editor_foreground_group(owner,editor,owner,nil));
    assert(!is_editor_foreground_group(0,editor,owner,nil));
    assert(!is_editor_foreground_group(-1,editor,owner,nil));

    EditorPanelVisibility visibility;
    panel->test_visible=YES;
    visibility.sync(panel,true);
    assert(panel->test_visible && panel->hides==0 && panel->shows==0);
    visibility.sync(panel,false);
    visibility.sync(panel,false);
    assert(!panel->test_visible && visibility.is_open(panel) && panel->hides==1);
    visibility.sync(panel,true);
    visibility.sync(panel,true);
    assert(panel->test_visible && panel->shows==1);
    panel->test_visible=NO; // Native close while visible.
    visibility.sync(panel,true);
    assert(!visibility.is_open(panel) && panel->shows==1);
    [panel release];
}

// A transient surface remaining on the old display must not keep lowering
// and raising the stationary editor as the surface is shown and hidden.
static void check_remote_surface_order() {
    const auto screen=[[NSScreen mainScreen] frame];
    auto* panel=[[HexFixturePanel alloc] initWithContentRect:NSMakeRect(NSMidX(screen),NSMidY(screen),320,240)
        styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
    auto* surface=[[HexFixturePanel alloc] initWithContentRect:NSMakeRect(0,0,120,80)
        styleMask:NSWindowStyleMaskBorderless backing:NSBackingStoreBuffered defer:NO];
    EditorPanelVisibility::configure(panel);
    panel->test_visible=YES;
    assert([panel screen] && NSEqualRects([[panel screen] frame],screen));
    [surface setLevel:NSNormalWindowLevel];
    surface->reported_frame=NSMakeRect(NSMinX(screen),NSMaxY(screen)+40,120,80);
    for(int pass=0;pass<8;++pass) {
        surface->test_visible=pass%2==0;
        sync_editor_window_order(panel);
        assert([panel level]==NSFloatingWindowLevel);
    }
    // A real menu on the editor's display must still be reachable.
    surface->reported_frame=[panel frame];
    surface->test_visible=YES;
    sync_editor_window_order(panel);
    assert([panel level]==NSNormalWindowLevel);
    surface->test_visible=NO;
    sync_editor_window_order(panel);
    assert([panel level]==NSFloatingWindowLevel);
    // When multiple displays are attached, move the real hidden host frame
    // between them while the original surface remains in place.
    const auto home=[panel frame];
    for(NSScreen* display in [NSScreen screens]) {
        const auto bounds=[display visibleFrame];
        if(NSIntersectsRect(home,bounds) || NSWidth(bounds)<640 || NSHeight(bounds)<480) continue;
        surface->test_visible=YES;
        [panel setFrameOrigin:NSMakePoint(NSMidX(bounds)-160,NSMidY(bounds)-120)];
        assert(NSEqualRects([[panel screen] frame],[display frame]));
        sync_editor_window_order(panel);
        assert([panel level]==NSFloatingWindowLevel);
        [panel setFrameOrigin:home.origin];
        sync_editor_window_order(panel);
        assert([panel level]==NSNormalWindowLevel);
        surface->test_visible=NO;
        sync_editor_window_order(panel);
        assert([panel level]==NSFloatingWindowLevel);
    }
    panel->test_visible=NO;
    [surface release];
    [panel release];
}

static void check_editor_placement() {
    const auto screen=[[NSScreen mainScreen] visibleFrame];
    auto* original=[[HexFixturePanel alloc] initWithContentRect:NSMakeRect(0,0,320,240)
        styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
    auto* replacement=[[HexFixturePanel alloc] initWithContentRect:NSMakeRect(0,0,480,320)
        styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
    assert(original && replacement && NSWidth(screen)>480);
    EditorPanelVisibility visibility;
    original->test_visible=YES;
    for(const auto dx:{32.0,86.0}) {
        // Deliberately move the old window again before a repeated handoff.
        [original setFrameTopLeftPoint:NSMakePoint(NSMinX(screen)+dx,NSMaxY(screen)-40)];
        const auto position=editor_window_position(original);
        assert(position);
        visibility.sync(original,false);
        visibility.sync(original,true);
        assert(NSEqualPoints(NSMakePoint(position->x,position->y),
            NSMakePoint(NSMinX([original frame]),NSMaxY([original frame]))));
        restore_editor_window_position(replacement,*position);
        assert(NSMinX([replacement frame])==position->x);
        assert(NSMaxY([replacement frame])==position->y);
        assert(![replacement isVisible]);
    }
    restore_editor_window_position(replacement,EditorPosition{900000,900000});
    assert(NSIntersectsRect([replacement frame],screen));

    // A display configuration can leave just a sliver of a formerly usable
    // window position on screen. There must be enough title bar to recover it.
    auto rightmost=screen;
    for(NSScreen* display in [NSScreen screens]) {
        const auto visible=[display visibleFrame];
        if(NSMaxX(visible)>NSMaxX(rightmost)) rightmost=visible;
    }
    const EditorPosition sliver{NSMaxX(rightmost)-1,NSMidY(rightmost)};
    restore_editor_window_position(replacement,sliver);
    assert(NSMinX([replacement frame])!=sliver.x);

    [replacement release];
    [original release];
}

class ResizeView : public IPlugView {
    NSWindow* window;
public:
    explicit ResizeView(NSWindow* window):window(window) {}
    int calls=0;
    int constraints=0;
    bool accepts=false;
    bool resizable=false;
    tresult constraint_result=kResultOk;
    int focus_gained=0,focus_lost=0;
    int key_downs=0,key_ups=0,last_key=0,last_modifiers=0;
    char16 last_character=0;
    bool handles_keys=false;
    EditorFrame* callback_frame=nullptr;
    NSEvent* nested_down=nil;
    bool refocus_on_down=false,refocus_on_up=false,reenter_on_up=false;

    tresult PLUGIN_API queryInterface(const TUID,void** out) override {
        if(out) *out=nullptr;
        return kNoInterface;
    }
    uint32 PLUGIN_API addRef() override { return 1; }
    uint32 PLUGIN_API release() override { return 1; }
    tresult PLUGIN_API isPlatformTypeSupported(FIDString) override { return kNotImplemented; }
    tresult PLUGIN_API attached(void*,FIDString) override { return kNotImplemented; }
    tresult PLUGIN_API removed() override { return kNotImplemented; }
    tresult PLUGIN_API onWheel(float) override { return kNotImplemented; }
    tresult PLUGIN_API onKeyDown(char16 character,int16 key,int16 modifiers) override {
        ++key_downs;last_character=character;last_key=key;last_modifiers=modifiers;
        if(refocus_on_down) {
            refocus_on_down=false;
            callback_frame->focus_changed(false);
            callback_frame->focus_changed(true);
        }
        return handles_keys?kResultOk:kResultFalse;
    }
    tresult PLUGIN_API onKeyUp(char16 character,int16 key,int16 modifiers) override {
        ++key_ups;last_character=character;last_key=key;last_modifiers=modifiers;
        if(refocus_on_up) {
            refocus_on_up=false;
            callback_frame->focus_changed(false);
            callback_frame->focus_changed(true);
        }
        if(reenter_on_up) {
            reenter_on_up=false;
            assert(callback_frame->handle_key_event(nested_down));
        }
        return handles_keys?kResultOk:kResultFalse;
    }
    tresult PLUGIN_API getSize(ViewRect*) override { return kNotImplemented; }
    tresult PLUGIN_API onFocus(TBool focused) override {
        if(focused) ++focus_gained;else ++focus_lost;
        return kResultOk;
    }
    tresult PLUGIN_API setFrame(IPlugFrame*) override { return kNotImplemented; }
    tresult PLUGIN_API canResize() override { return resizable?kResultOk:kResultFalse; }
    tresult PLUGIN_API checkSizeConstraint(ViewRect* rect) override {
        ++constraints;
        if(constraint_result!=kResultOk) return constraint_result;
        if(rect->right>600) rect->right=600;
        return kResultOk;
    }
    tresult PLUGIN_API onSize(ViewRect* rect) override {
        ++calls;
        const auto content=[[window contentView] bounds].size;
        assert(NSEqualSizes(content,NSMakeSize(rect->right-rect->left,rect->bottom-rect->top)));
        return accepts?kResultOk:kInvalidArgument;
    }
};

static void check_deferred_editor_size() {
    class DeferredView final : public ResizeView {
        NSView* parent=nil;
        IPlugFrame* frame=nullptr;
        const int width;
    public:
        int removals=0;
        explicit DeferredView(int width):ResizeView(nil),width(width) {}
        tresult PLUGIN_API isPlatformTypeSupported(FIDString type) override {
            return !std::strcmp(type,kPlatformTypeNSView)?kResultOk:kResultFalse;
        }
        tresult PLUGIN_API setFrame(IPlugFrame* host) override {
            frame=host;
            return kResultOk;
        }
        tresult PLUGIN_API attached(void* host,FIDString) override {
            parent=static_cast<NSView*>(host);
            // Exercise an initial resize request during attachment.
            if(width==800) {
                ViewRect rect{};
                assert(getSize(&rect)==kResultOk);
                return frame->resizeView(this,&rect);
            }
            return kResultOk;
        }
        tresult PLUGIN_API getSize(ViewRect* rect) override {
            if(!parent || !width) return kNotInitialized;
            *rect=ViewRect(0,0,width,380);
            return kResultOk;
        }
        tresult PLUGIN_API onSize(ViewRect*) override {
            ++calls;
            return kResultOk;
        }
        tresult PLUGIN_API removed() override {
            ++removals;
            parent=nil;
            return kResultOk;
        }
    };
    EditorWindow editor(0);
    NSWindow* key=[NSApp keyWindow];
    editor.prepare_panel();
    editor.prepare_panel();
    HexVSTEditorPanel* prepared=nil;
    for(NSWindow* candidate in [NSApp windows]) {
        if([candidate isKindOfClass:[HexVSTEditorPanel class]]) {
            assert(!prepared);
            prepared=static_cast<HexVSTEditorPanel*>(candidate);
        }
    }
    assert(prepared && ![prepared isVisible] && ![prepared canBecomeKeyWindow]);
    assert(!editor.is_open() && !editor.position() && [NSApp keyWindow]==key);
    assert(editor.close()); // A toggle checks and closes any older view first.
    for(int width:{720,800,0,4097}) {
        DeferredView view(width);
        const auto opened=editor.open(&view,false);
        if(width==720 || width==800) {
            assert(opened==EditorState::Open);
            if(width==720) assert([prepared isVisible]);
            const auto position=editor.position();
            assert(position && position->width==width && position->height==380);
            assert(view.calls==1);
            assert(editor.close());
        } else {
            assert(opened==EditorState::Unavailable);
        }
        assert(!editor.is_open() && view.removals==1);
    }
}

static void check_focus(NSWindowStyleMask style) {
    auto* window=[[NSWindow alloc] initWithContentRect:NSMakeRect(0,0,320,240)
        styleMask:style backing:NSBackingStoreBuffered defer:NO];
    assert(window && ![window isVisible]);
    ResizeView view(window);
    EditorFrame host(window,&view);
    auto* delegate=[[HexVSTEditorResizeDelegate alloc] initWithEditorFrame:&host];
    assert([delegate respondsToSelector:@selector(windowDidBecomeKey:)]);
    assert([delegate respondsToSelector:@selector(windowDidResignKey:)]);
    auto* gained=[NSNotification notificationWithName:NSWindowDidBecomeKeyNotification object:window];
    auto* lost=[NSNotification notificationWithName:NSWindowDidResignKeyNotification object:window];
    [delegate windowDidBecomeKey:gained];
    [delegate windowDidBecomeKey:gained];
    assert(view.focus_gained==1 && view.focus_lost==0);
    [delegate windowDidResignKey:lost];
    [delegate windowDidResignKey:lost];
    assert(view.focus_gained==1 && view.focus_lost==1);
    [delegate windowDidBecomeKey:gained];
    host.focus_changed(false); // EditorWindow::close before detaching the view.
    assert(view.focus_gained==2 && view.focus_lost==2);
    host.invalidate();
    [delegate windowDidBecomeKey:gained];
    assert(view.focus_gained==2 && view.focus_lost==2);
    [delegate release];
    [window release];
}

@interface MarkedTextResponder : NSView
@end
@implementation MarkedTextResponder
- (BOOL)acceptsFirstResponder { return YES; }
- (BOOL)hasMarkedText { return YES; }
@end

@interface TextResponder : NSView
@end
@implementation TextResponder
- (BOOL)acceptsFirstResponder { return YES; }
- (BOOL)hasMarkedText { return NO; }
@end

@interface ReentrantTextResponder : NSView {
@public
    EditorFrame* host;
    NSEvent* nested;
    BOOL armed;
}
@end
@implementation ReentrantTextResponder
- (BOOL)acceptsFirstResponder { return YES; }
- (BOOL)hasMarkedText {
    if(armed) {
        armed=NO;
        [[self window] makeFirstResponder:nil];
        assert(host->handle_key_event(nested));
    }
    return YES;
}
@end

static NSEvent* key_event(NSWindow* window,NSEventType type,unichar character,
                          unsigned short code,NSEventModifierFlags modifiers=0,bool repeat=false,
                          NSTimeInterval timestamp=[[NSProcessInfo processInfo] systemUptime]) {
    NSString* text=[NSString stringWithCharacters:&character length:1];
    return [NSEvent keyEventWithType:type location:NSZeroPoint modifierFlags:modifiers
        timestamp:timestamp windowNumber:[window windowNumber] context:nil
        characters:text charactersIgnoringModifiers:text isARepeat:repeat keyCode:code];
}

static void check_transport_space() {
    auto* window=[[NSWindow alloc] initWithContentRect:NSMakeRect(0,0,320,240)
        styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
    ResizeView view(window);
    EditorFrame host(window,&view);
    view.handles_keys=true;
    bool press=false;
    assert(host.try_reserve_transport_space(key_event(window,NSEventTypeKeyDown,' ',49),
                                            &press,false) && !press);
    host.begin_transport_input();
    auto* down=key_event(window,NSEventTypeKeyDown,' ',49);
    auto* up=key_event(window,NSEventTypeKeyUp,' ',49);
    assert(!host.handle_key_event(down,&press) && !press);
    host.focus_changed(true);
    // With the option off, the plug-in can claim both halves.
    assert(host.handle_key_event(down) && host.handle_key_event(up));
    assert(view.key_downs==1 && view.key_ups==1);
    // Only the first physical down toggles; repeats and release stay reserved
    // even if the user adds a modifier while still holding the key.
    assert(host.handle_key_event(down,&press) && press);
    // A prior panel's release cannot unpair the fresh press.
    assert(host.handle_key_event(key_event(window,NSEventTypeKeyUp,' ',49,0,false,0),&press) && !press);
    assert(host.handle_key_event(down,&press) && !press);
    press=false;
    assert(host.handle_key_event(
        key_event(window,NSEventTypeKeyDown,' ',49,NSEventModifierFlagShift,true),&press) && !press);
    assert(host.handle_key_event(up,&press) && !press);
    assert(view.key_downs==1 && view.key_ups==1);
    assert(host.handle_key_event(
        key_event(window,NSEventTypeKeyDown,' ',49,NSEventModifierFlagShift),&press) && !press);
    assert(view.last_modifiers==kShiftKey);
    assert(host.handle_key_event(up,&press));
    assert(host.handle_key_event(key_event(window,NSEventTypeKeyDown,'a',0),&press) && !press);
    assert(host.handle_key_event(key_event(window,NSEventTypeKeyUp,'a',0),&press));
    assert(view.key_downs==3 && view.key_ups==3);
    auto* text=[[MarkedTextResponder alloc] initWithFrame:NSMakeRect(0,0,20,20)];
    [[window contentView] addSubview:text];
    assert([window makeFirstResponder:text]);
    assert(host.handle_key_event(down,&press) && press);
    assert(host.handle_key_event(up,&press) && !press);
    assert(view.key_downs==3 && view.key_ups==3);
    [window makeFirstResponder:nil];
    [text removeFromSuperview];[text release];
    [window release];
}

static void check_keys() {
    auto* window=[[NSWindow alloc] initWithContentRect:NSMakeRect(0,0,320,240)
        styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
    auto* other=[[NSWindow alloc] initWithContentRect:NSMakeRect(0,0,320,240)
        styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
    ResizeView view(window);
    EditorFrame host(window,&view);
    auto* down=key_event(window,NSEventTypeKeyDown,NSLeftArrowFunctionKey,123,
                         NSEventModifierFlagShift|NSEventModifierFlagCommand);
    // A layout/input-source change can alter the key-up character while the
    // physical key remains the same; the SDK must receive the original key.
    auto* up=key_event(window,NSEventTypeKeyUp,'a',123);
    assert(!host.handle_key_event(down)); // Not focused.
    host.focus_changed(true);
    view.handles_keys=true;
    assert(host.handle_key_event(down));
    assert(view.key_downs==1 && view.last_key==KEY_LEFT &&
           view.last_modifiers==(kShiftKey|kCommandKey));
    view.handles_keys=false; // Ownership stays with the down even if SDK responses change.
    assert(host.handle_key_event(up) && view.key_ups==1 && view.last_key==KEY_LEFT);
    auto* f1=key_event(window,NSEventTypeKeyDown,NSF1FunctionKey,122);
    assert(!host.handle_key_event(f1) && view.last_key==KEY_F1);
    const auto initial_downs=view.key_downs;
    view.handles_keys=true;
    assert(!host.handle_key_event(f1) && view.key_downs==initial_downs);
    const auto initial_ups=view.key_ups;
    assert(!host.handle_key_event(key_event(window,NSEventTypeKeyUp,NSF1FunctionKey,122)) &&
           view.key_ups==initial_ups);
    const auto calls=view.key_downs;
    assert(!host.handle_key_event(key_event(other,NSEventTypeKeyDown,NSLeftArrowFunctionKey,123)));
    assert(view.key_downs==calls);
    view.handles_keys=false;
    assert(!host.handle_key_event(down));
    auto* marked=[[MarkedTextResponder alloc] initWithFrame:NSMakeRect(0,0,20,20)];
    [[window contentView] addSubview:marked];
    assert([window makeFirstResponder:marked]);
    const auto ups=view.key_ups;
    assert(!host.handle_key_event(up) && view.key_ups==ups);
    assert(!host.handle_key_event(down) && view.key_downs==calls+1);
    assert(!host.handle_key_event(up));
    [window makeFirstResponder:nil];
    view.handles_keys=true;
    assert(host.handle_key_event(down));
    assert([window makeFirstResponder:marked]);
    const auto sdk_ups=view.key_ups;
    assert(host.handle_key_event(up) && view.key_ups==sdk_ups+1);
    [window makeFirstResponder:nil];
    [marked removeFromSuperview];[marked release];
    auto* reentrant=[[ReentrantTextResponder alloc] initWithFrame:NSMakeRect(0,0,20,20)];
    reentrant->host=&host;
    reentrant->nested=key_event(window,NSEventTypeKeyDown,'a',123);
    [[window contentView] addSubview:reentrant];
    assert([window makeFirstResponder:reentrant]);
    reentrant->armed=YES;
    const auto before_nested=view.key_downs;
    assert(!host.handle_key_event(down) && view.key_downs==before_nested+1);
    const auto before_nested_up=view.key_ups;
    assert(!host.handle_key_event(up) && view.key_ups==before_nested_up+1);
    [reentrant removeFromSuperview];[reentrant release];
    assert(host.handle_key_event(down));
    auto* release_responder=[[ReentrantTextResponder alloc] initWithFrame:NSMakeRect(0,0,20,20)];
    release_responder->host=&host;
    release_responder->nested=key_event(window,NSEventTypeKeyDown,'a',123);
    [[window contentView] addSubview:release_responder];
    assert([window makeFirstResponder:release_responder]);
    release_responder->armed=YES;
    const auto before_release_downs=view.key_downs;
    const auto before_release_ups=view.key_ups;
    assert(host.handle_key_event(up));
    assert(view.key_downs==before_release_downs && view.key_ups==before_release_ups+1);
    [window makeFirstResponder:nil];
    [release_responder removeFromSuperview];[release_responder release];
    assert(host.handle_key_event(down));
    host.focus_changed(false);
    assert(!host.handle_key_event(up));
    host.focus_changed(true);
    assert(!host.handle_key_event(up)); // An unmatched up is not delivered to the SDK.
    const auto final_calls=view.key_downs;
    host.invalidate();
    assert(!host.handle_key_event(down) && view.key_downs==final_calls);
    [other release];[window release];
}

static void check_printable_keys() {
    auto* window=[[NSWindow alloc] initWithContentRect:NSMakeRect(0,0,320,240)
        styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
    ResizeView view(window);
    EditorFrame host(window,&view);
    view.callback_frame=&host;
    host.focus_changed(true);
    view.handles_keys=true;
    auto* down=key_event(window,NSEventTypeKeyDown,'A',0,NSEventModifierFlagShift);
    auto* up=key_event(window,NSEventTypeKeyUp,'x',0);
    assert(host.handle_key_event(down));
    assert(view.last_character=='A' && view.last_key==CharToVirtualKeyCode('A') &&
           view.last_modifiers==kShiftKey);
    assert(host.handle_key_event(key_event(window,NSEventTypeKeyDown,'a',0)) &&
           view.last_character=='a' && view.last_key==CharToVirtualKeyCode('A'));
    assert(host.handle_key_event(up) && view.last_character=='A' &&
           view.last_key==CharToVirtualKeyCode('A'));
    auto* shifted=[NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:NSEventModifierFlagShift timestamp:0 windowNumber:[window windowNumber]
        context:nil characters:@"!" charactersIgnoringModifiers:@"1" isARepeat:NO keyCode:18];
    assert(host.handle_key_event(shifted) && view.last_character=='!' &&
           view.last_key==CharToVirtualKeyCode('1') && view.last_modifiers==kShiftKey);
    assert(host.handle_key_event(key_event(window,NSEventTypeKeyUp,'1',18)));
    assert(host.handle_key_event(down));
    const auto before_handoff=view.key_ups;
    assert(!host.handle_key_event(key_event(window,NSEventTypeKeyDown,0x00e9,0,NSEventModifierFlagOption)));
    assert(view.key_ups==before_handoff+1 && view.last_character=='A');
    assert(!host.handle_key_event(up) && view.key_ups==before_handoff+1);
    assert(host.handle_key_event(down));
    view.refocus_on_up=true;
    assert(!host.handle_key_event(key_event(window,NSEventTypeKeyDown,0x00e9,0,NSEventModifierFlagOption)));
    view.handles_keys=false;
    const auto before_new_press=view.key_downs;
    assert(!host.handle_key_event(down) && view.key_downs==before_new_press+1);
    assert(!host.handle_key_event(up));
    view.handles_keys=true;
    assert(host.handle_key_event(down));
    view.nested_down=down;
    view.reenter_on_up=true;
    assert(!host.handle_key_event(key_event(window,NSEventTypeKeyDown,0x00e9,0,NSEventModifierFlagOption)));
    const auto before_shared_up=view.key_ups;
    assert(!host.handle_key_event(up) && view.key_ups==before_shared_up+1);
    assert(host.handle_key_event(down));
    auto* native_text=[[NSTextView alloc] initWithFrame:NSMakeRect(0,0,80,20)];
    [[window contentView] addSubview:native_text];
    assert([window makeFirstResponder:native_text]);
    auto* repeat=[NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:0 timestamp:0 windowNumber:[window windowNumber] context:nil
        characters:@"a" charactersIgnoringModifiers:@"a" isARepeat:YES keyCode:0];
    assert(!host.handle_key_event(repeat));
    [native_text keyDown:repeat];
    assert([[native_text string] isEqualToString:@"a"]);
    assert(!host.handle_key_event(up));
    [window makeFirstResponder:nil];
    [native_text removeFromSuperview];[native_text release];
    view.handles_keys=false;
    auto* punctuation=key_event(window,NSEventTypeKeyDown,'.',47);
    assert(!host.handle_key_event(punctuation) && view.last_character=='.' && view.last_key==0);
    const auto calls=view.key_downs;
    view.handles_keys=true;
    assert(!host.handle_key_event(punctuation) && view.key_downs==calls);
    assert(!host.handle_key_event(key_event(window,NSEventTypeKeyUp,'.',47)));
    auto* tab=key_event(window,NSEventTypeKeyDown,'\t',48);
    assert(host.handle_key_event(tab) && view.last_character==0 && view.last_key==KEY_TAB);
    assert(host.handle_key_event(key_event(window,NSEventTypeKeyUp,'\t',48)));
    const auto after_tab=view.key_downs;
    auto* text=[[TextResponder alloc] initWithFrame:NSMakeRect(0,0,20,20)];
    [[window contentView] addSubview:text];
    assert([window makeFirstResponder:text]);
    assert(!host.handle_key_event(down) && view.key_downs==after_tab);
    assert(!host.handle_key_event(tab) && view.key_downs==after_tab);
    [window makeFirstResponder:nil];
    assert(!host.handle_key_event(repeat) && view.key_downs==after_tab);
    assert(!host.handle_key_event(up));
    assert(!host.handle_key_event(key_event(window,NSEventTypeKeyUp,'\t',48)));
    [text removeFromSuperview];[text release];
    assert(!host.handle_key_event(key_event(window,NSEventTypeKeyDown,'a',0,NSEventModifierFlagOption)));
    assert(!host.handle_key_event(repeat));
    assert(!host.handle_key_event(up));
    assert(!host.handle_key_event(key_event(window,NSEventTypeKeyDown,0x00e9,0)));
    assert(!host.handle_key_event(repeat));
    assert(!host.handle_key_event(up));
    assert(view.key_downs==after_tab);
    host.invalidate();
    [window release];
}

static void check_reentrant_keys() {
    auto* window=[[NSWindow alloc] initWithContentRect:NSMakeRect(0,0,320,240)
        styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
    ResizeView view(window);
    EditorFrame host(window,&view);
    view.callback_frame=&host;
    auto* down=key_event(window,NSEventTypeKeyDown,NSLeftArrowFunctionKey,123);
    auto* up=key_event(window,NSEventTypeKeyUp,NSLeftArrowFunctionKey,123);
    host.focus_changed(true);
    view.handles_keys=true;
    view.refocus_on_down=true;
    assert(host.handle_key_event(down));
    view.handles_keys=false;
    assert(!host.handle_key_event(down)); // The old focus epoch did not retain the key.
    assert(!host.handle_key_event(up));

    view.handles_keys=true;
    assert(host.handle_key_event(down));
    view.nested_down=down;
    view.reenter_on_up=true;
    assert(host.handle_key_event(up));
    assert(host.handle_key_event(up)); // The nested down retains its own release.
    host.invalidate();
    [window release];
}

static void check_editor_handoff_resize() {
    const auto screen=[[NSScreen mainScreen] visibleFrame];
    assert(NSWidth(screen)>700 && NSHeight(screen)>450);
    const auto style=NSWindowStyleMaskTitled|NSWindowStyleMaskClosable|NSWindowStyleMaskResizable;

    // 1. Resize an open resizable view (320x240 -> 540x360), then hand off through
    //    Move -> Undo -> Redo onto fresh default-sized (320x240) resizable successors.
    auto* donor=[[HexFixturePanel alloc] initWithContentRect:NSMakeRect(0,0,320,240)
        styleMask:style backing:NSBackingStoreBuffered defer:NO];
    assert(donor);
    ResizeView donor_view(donor);
    donor_view.resizable=true;
    donor_view.accepts=true;
    EditorFrame donor_frame(donor,&donor_view);
    ViewRect resized(0,0,540,360);
    assert(donor_frame.resizeView(&donor_view,&resized)==kResultOk);
    [donor setFrameTopLeftPoint:NSMakePoint(NSMinX(screen)+48.0,NSMaxY(screen)-48.0)];
    auto placement=editor_window_position(donor,donor_frame.current_accepted_size());
    assert(placement && placement->has_size() && placement->width==540 && placement->height==360);
    const auto expected_x=placement->x, expected_y=placement->y;
    donor_frame.invalidate();
    [donor release];

    // Verify wire round-trip and malformed query rejection for sized ReopenEditor.
    ControllerQuery query{};
    query.kind=REOPEN_EDITOR;
    std::memcpy(&query.revision,&placement->x,8);
    std::memcpy(&query.bits,&placement->y,8);
    query.id=(static_cast<uint32>(placement->width)<<16)|placement->height;
    assert(valid_controller_query(query));
    const auto decoded=editor_reopen_position(query);
    assert(decoded.x==expected_x && decoded.y==expected_y && decoded.width==540 && decoded.height==360);
    ControllerQuery malformed=query;
    malformed.id=2; // width == 0, height == 2
    assert(!valid_controller_query(malformed));
    malformed.id=(4097u<<16)|360u;
    assert(!valid_controller_query(malformed));
    malformed.id=1; // position-only still valid
    assert(valid_controller_query(malformed) && !editor_reopen_position(malformed).has_size());

    for(int step=0;step<3;++step) { // Move, Undo, Redo
        auto* successor=[[HexFixturePanel alloc] initWithContentRect:NSMakeRect(0,0,320,240)
            styleMask:style backing:NSBackingStoreBuffered defer:NO];
        assert(successor);
        ResizeView view(successor);
        view.resizable=true;
        view.accepts=true;
        EditorFrame frame(successor,&view);
        frame.restore_content_size(NSMakeSize(placement->width,placement->height));
        restore_editor_window_position(successor,*placement);
        assert(view.constraints==1 && view.calls==1);
        assert(NSEqualSizes([[successor contentView] bounds].size,NSMakeSize(540,360)));
        assert(NSEqualSizes(frame.current_accepted_size(),NSMakeSize(540,360)));
        assert(NSMinX([successor frame])==expected_x && NSMaxY([successor frame])==expected_y);
        placement=editor_window_position(successor,frame.current_accepted_size());
        assert(placement && placement->width==540 && placement->height==360);
        frame.invalidate();
        [successor release];
    }

    // 2. Successor that constrains prior width (700x400 -> 600x400) opens at constrained size.
    {
        auto* successor=[[HexFixturePanel alloc] initWithContentRect:NSMakeRect(0,0,320,240)
            styleMask:style backing:NSBackingStoreBuffered defer:NO];
        ResizeView view(successor);
        view.resizable=true;
        view.accepts=true;
        EditorFrame frame(successor,&view);
        frame.restore_content_size(NSMakeSize(700,400));
        restore_editor_window_position(successor,EditorPosition{expected_x,expected_y,700,400});
        assert(view.constraints==1 && view.calls==1);
        assert(NSEqualSizes([[successor contentView] bounds].size,NSMakeSize(600,400)));
        assert(NSEqualSizes(frame.current_accepted_size(),NSMakeSize(600,400)));
        assert(NSMinX([successor frame])==expected_x && NSMaxY([successor frame])==expected_y);
        frame.invalidate();
        [successor release];
    }

    // 3. Successor that refuses prior dimensions in onSize retains its default accepted size.
    {
        auto* successor=[[HexFixturePanel alloc] initWithContentRect:NSMakeRect(0,0,320,240)
            styleMask:style backing:NSBackingStoreBuffered defer:NO];
        ResizeView view(successor);
        view.resizable=true;
        view.accepts=false;
        EditorFrame frame(successor,&view);
        frame.restore_content_size(NSMakeSize(540,360));
        restore_editor_window_position(successor,EditorPosition{expected_x,expected_y,540,360});
        assert(view.constraints==1 && view.calls==1);
        assert(NSEqualSizes([[successor contentView] bounds].size,NSMakeSize(320,240)));
        assert(NSEqualSizes(frame.current_accepted_size(),NSMakeSize(320,240)));
        assert(NSMinX([successor frame])==expected_x && NSMaxY([successor frame])==expected_y);
        frame.invalidate();
        [successor release];
    }

    // 4. Non-resizable successor keeps its default size without calling checkSizeConstraint/onSize.
    {
        auto* successor=[[HexFixturePanel alloc] initWithContentRect:NSMakeRect(0,0,320,240)
            styleMask:NSWindowStyleMaskTitled|NSWindowStyleMaskClosable
            backing:NSBackingStoreBuffered defer:NO];
        ResizeView view(successor);
        view.resizable=false;
        view.accepts=true;
        EditorFrame frame(successor,&view);
        frame.restore_content_size(NSMakeSize(540,360));
        assert(view.constraints==0 && view.calls==0);
        assert(NSEqualSizes([[successor contentView] bounds].size,NSMakeSize(320,240)));
        assert(NSEqualSizes(frame.current_accepted_size(),NSMakeSize(320,240)));
        frame.invalidate();
        [successor release];
    }

    // 5. Resizable successor returning kNotImplemented from checkSizeConstraint still applies via onSize.
    {
        auto* successor=[[HexFixturePanel alloc] initWithContentRect:NSMakeRect(0,0,320,240)
            styleMask:style backing:NSBackingStoreBuffered defer:NO];
        ResizeView view(successor);
        view.resizable=true;
        view.accepts=true;
        view.constraint_result=kNotImplemented;
        EditorFrame frame(successor,&view);
        frame.restore_content_size(NSMakeSize(540,360));
        assert(view.constraints==1 && view.calls==1);
        assert(NSEqualSizes([[successor contentView] bounds].size,NSMakeSize(540,360)));
        assert(NSEqualSizes(frame.current_accepted_size(),NSMakeSize(540,360)));
        frame.invalidate();
        [successor release];
    }
}

@interface SpaceStealingNSView : NSView {
@public
    int space_events;
    int other_events;
}
@end
@implementation SpaceStealingNSView
- (BOOL)acceptsFirstResponder { return YES; }
- (void)keyDown:(NSEvent*)event {
    if([event keyCode]==49) ++space_events;
    else ++other_events;
}
- (void)keyUp:(NSEvent*)event {
    if([event keyCode]==49) ++space_events;
    else ++other_events;
}
- (BOOL)performKeyEquivalent:(NSEvent*)event {
    if([event keyCode]==49) {
        ++space_events;
        return YES;
    }
    ++other_events;
    return YES;
}
@end

// A focused plug-in control. It passes keys on unless it uses them.
@interface SoloKeyNSView : NSView {
@public
    BOOL uses_keys;
    int key_downs;
}
@end
@implementation SoloKeyNSView
- (BOOL)acceptsFirstResponder { return YES; }
- (void)keyDown:(NSEvent*)event {
    ++key_downs;
    if(!uses_keys) [super keyDown:event];
}
@end

// The plug-in sees the solo keys first. Hex gets only the presses it leaves
// unused, whether or not Space controls transport.
static void check_solo_keys_after_plugin() {
    class AttachedView final : public ResizeView {
    public:
        NSWindow* host_window=nil;
        AttachedView():ResizeView(nil) {}
        tresult PLUGIN_API isPlatformTypeSupported(FIDString) override { return kResultOk; }
        tresult PLUGIN_API attached(void* parent,FIDString) override {
            host_window=[static_cast<NSView*>(parent) window];
            return kResultOk;
        }
        tresult PLUGIN_API removed() override { return kResultOk; }
        tresult PLUGIN_API getSize(ViewRect* rect) override {
            *rect=ViewRect(0,0,320,200);
            return kResultOk;
        }
    };
    EditorWindow editor(0);
    std::vector<EditorShortcut> presses;
    editor.configure_solo_keys(
        [](void* context,EditorShortcut shortcut) {
            static_cast<std::vector<EditorShortcut>*>(context)->push_back(shortcut);
        },
        &presses);
    AttachedView view;
    assert(editor.open(&view,false)==EditorState::Open);
    NSWindow* window=view.host_window;
    assert(window);
    // AppKit drops key events for a window that is not key, and this hidden
    // process never activates. Start at the window, after NSApp's dispatch.
    // `check_keys` covers the SDK view, which can claim a key before that.
    const auto press=[&](unichar character,unsigned short code,NSEventModifierFlags flags,bool repeat) {
        [window sendEvent:key_event(window,NSEventTypeKeyDown,character,code,flags,repeat)];
        [window sendEvent:key_event(window,NSEventTypeKeyUp,character,code,flags)];
    };
    const auto expect=[&](std::vector<EditorShortcut> expected) {
        assert(presses==expected);
        presses.clear();
    };
    const auto shift=NSEventModifierFlagShift,option=NSEventModifierFlagOption;
    auto* control=[[SoloKeyNSView alloc] initWithFrame:NSMakeRect(0,0,80,20)];
    [[window contentView] addSubview:control];
    assert([window makeFirstResponder:control]);
    press('s',1,0,false);
    press('S',1,NSEventModifierFlagCapsLock,false);
    press('S',1,shift,false);
    press('s',1,option,false);
    press('S',1,shift|option,false);
    assert(control->key_downs==5);
    expect({EditorShortcut::SoloIsolate,EditorShortcut::SoloIsolate,EditorShortcut::SoloToggle,
            EditorShortcut::SoloClearAll,EditorShortcut::SoloToggleLock});
    // The letter decides on a Latin layout, the key position on any other.
    press('s',41,0,false);
    press(0x044b,1,0,false);
    expect({EditorShortcut::SoloIsolate,EditorShortcut::SoloIsolate});
    // Repeats, other keys, other modifiers and stale presses never solo.
    press('s',1,0,true);
    press('o',1,0,false);
    press('s',1,NSEventModifierFlagControl,false);
    press('s',1,NSEventModifierFlagFunction,false);
    [window keyDown:key_event(window,NSEventTypeKeyDown,'s',1,0,false,0)];
    expect({});

    control->uses_keys=YES;
    press('s',1,0,false);
    expect({});
    control->uses_keys=NO;
    auto* text=[[NSTextView alloc] initWithFrame:NSMakeRect(0,0,80,20)];
    [[window contentView] addSubview:text];
    assert([window makeFirstResponder:text]);
    press('s',1,0,false);
    press('S',1,shift,false);
    assert([[text string] isEqualToString:@"sS"]);
    expect({});

    // With nothing focused, the panel receives the key directly.
    [window makeFirstResponder:nil];
    press('s',1,0,false);
    expect({EditorShortcut::SoloIsolate});
    [text removeFromSuperview];[text release];
    [control removeFromSuperview];[control release];
    assert(editor.close());
}

@interface SpaceStealingDelegate : NSObject <NSWindowDelegate>
@end
@implementation SpaceStealingDelegate
@end

static void check_plugin_cannot_steal_transport_space() {
    class SpaceStealingView final : public IPlugView {
        std::atomic<uint32> refs{1};
    public:
        NSWindow* host_window=nil;
        SpaceStealingNSView* plugin_view=nil;
        id plugin_monitor=nil;
        int monitor_space_events=0;
        int monitor_other_events=0;
        int sdk_key_events=0;
        int focus_true=0;
        int focus_false=0;
        ~SpaceStealingView() {
            if(plugin_monitor) {
                [NSEvent removeMonitor:plugin_monitor];
                plugin_monitor=nil;
            }
            if(plugin_view) {
                [plugin_view removeFromSuperview];
                [plugin_view release];
                plugin_view=nil;
            }
        }
        tresult PLUGIN_API queryInterface(const TUID,void** out) override {
            if(out) *out=nullptr;
            return kNoInterface;
        }
        uint32 PLUGIN_API addRef() override { return ++refs; }
        uint32 PLUGIN_API release() override {
            const auto left=--refs;
            if(!left) delete this;
            return left;
        }
        tresult PLUGIN_API isPlatformTypeSupported(FIDString type) override {
            return type && !std::strcmp(type,kPlatformTypeNSView)?kResultOk:kResultFalse;
        }
        tresult PLUGIN_API attached(void* parent,FIDString) override {
            auto* nsview=static_cast<NSView*>(parent);
            host_window=[nsview window];
            plugin_view=[[SpaceStealingNSView alloc] initWithFrame:[nsview bounds]];
            [nsview addSubview:plugin_view];
            SpaceStealingView* self=this;
            plugin_monitor=[NSEvent addLocalMonitorForEventsMatchingMask:(NSEventMaskKeyDown|NSEventMaskKeyUp)
                handler:^NSEvent*(NSEvent* event) {
                    if([event keyCode]==49) {
                        ++self->monitor_space_events;
                        return nil;
                    }
                    ++self->monitor_other_events;
                    return event;
                }];
            return kResultOk;
        }
        tresult PLUGIN_API removed() override {
            if(plugin_monitor) {
                [NSEvent removeMonitor:plugin_monitor];
                plugin_monitor=nil;
            }
            if(plugin_view) {
                [plugin_view removeFromSuperview];
                [plugin_view release];
                plugin_view=nil;
            }
            return kResultOk;
        }
        tresult PLUGIN_API onWheel(float) override { return kNotImplemented; }
        tresult PLUGIN_API onKeyDown(char16,int16,int16) override { ++sdk_key_events; return kResultTrue; }
        tresult PLUGIN_API onKeyUp(char16,int16,int16) override { ++sdk_key_events; return kResultTrue; }
        tresult PLUGIN_API getSize(ViewRect* rect) override {
            if(!rect) return kInvalidArgument;
            *rect=ViewRect(0,0,320,200);
            return kResultOk;
        }
        tresult PLUGIN_API onFocus(TBool state) override {
            if(state) ++focus_true;
            else ++focus_false;
            return kResultOk;
        }
        tresult PLUGIN_API setFrame(IPlugFrame*) override { return kResultOk; }
        tresult PLUGIN_API canResize() override { return kResultFalse; }
        tresult PLUGIN_API checkSizeConstraint(ViewRect*) override { return kResultFalse; }
        tresult PLUGIN_API onSize(ViewRect*) override { return kResultOk; }
    };

    int transport_presses=0;
    EditorWindow editor(0);
    editor.configure_transport_space(
        true,
        [](void* context) { ++(*static_cast<int*>(context)); },
        &transport_presses);
    auto* view=new SpaceStealingView();
    view->addRef();
    const auto before_open=[[NSProcessInfo processInfo] systemUptime]-1.0;
    const auto opened=editor.open(view,false);
    assert(opened && *opened==EditorState::Open);
    assert(view->host_window!=nil && view->plugin_view!=nil);
    [view->host_window makeFirstResponder:view->plugin_view];

    // A worker can dequeue old input only after its panel has become visible.
    // No corresponding up is guaranteed, so the stale down must not own Space.
    [NSApp sendEvent:key_event(view->host_window,NSEventTypeKeyDown,' ',49,0,false,before_open)];
    assert(transport_presses==0);
    [view->host_window sendEvent:key_event(view->host_window,NSEventTypeKeyDown,' ',49,0,false,0)];
    assert(transport_presses==0 && view->monitor_space_events==0);
    [NSApp sendEvent:key_event(view->host_window,NSEventTypeKeyDown,' ',49,0,true)];
    assert(transport_presses==0);

    // 1. Nested nextEventMatchingMask: loop (or pump) preempts plug-in local monitor and views.
    auto* space_down=key_event(view->host_window,NSEventTypeKeyDown,' ',49);
    auto* space_repeat=key_event(view->host_window,NSEventTypeKeyDown,' ',49,0,true);
    auto* space_up=key_event(view->host_window,NSEventTypeKeyUp,' ',49);
    [NSApp postEvent:space_up atStart:YES];
    [NSApp postEvent:space_repeat atStart:YES];
    [NSApp postEvent:space_down atStart:YES];
    NSEvent* dequeued=[NSApp nextEventMatchingMask:NSEventMaskAny
                                         untilDate:[NSDate distantPast]
                                            inMode:NSDefaultRunLoopMode
                                           dequeue:YES];
    assert(dequeued==nil);
    assert(transport_presses==1);
    assert(view->monitor_space_events==0 && view->plugin_view->space_events==0 && view->sdk_key_events==0);

    // 2. Direct [NSApp sendEvent:] (modal/popup tracking loops) preempts local monitor and views.
    [NSApp sendEvent:space_down];
    [NSApp sendEvent:space_repeat];
    [NSApp sendEvent:space_up];
    assert(transport_presses==2);
    assert(view->monitor_space_events==0 && view->plugin_view->space_events==0 && view->sdk_key_events==0);

    // 3. Direct [panel performKeyEquivalent:] and [panel sendEvent:] never reach the plug-in.
    assert([view->host_window performKeyEquivalent:space_down]);
    [view->host_window sendEvent:space_up];
    assert(transport_presses==3);
    assert(view->monitor_space_events==0 && view->plugin_view->space_events==0 && view->sdk_key_events==0);

    // 4. Plug-in replacing [window setDelegate:] cannot break focus tracking or Space reservation.
    auto* rogue_delegate=[[SpaceStealingDelegate alloc] init];
    [view->host_window setDelegate:rogue_delegate];
    [[NSNotificationCenter defaultCenter] postNotificationName:NSWindowDidBecomeKeyNotification
                                                        object:view->host_window];
    assert(view->focus_true>=1);
    [NSApp sendEvent:space_down];
    [NSApp sendEvent:space_up];
    assert(transport_presses==4);
    assert(view->monitor_space_events==0 && view->plugin_view->space_events==0);

    // 5. Plug-in child / auxiliary window focused (main panel resigned key) still triggers transport.
    [[NSNotificationCenter defaultCenter] postNotificationName:NSWindowDidResignKeyNotification
                                                        object:view->host_window];
    assert(view->focus_false>=1);
    auto* child_window=[[NSWindow alloc] initWithContentRect:NSMakeRect(0,0,200,120)
        styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
    auto* child_view=[[SpaceStealingNSView alloc] initWithFrame:NSMakeRect(0,0,200,120)];
    [[child_window contentView] addSubview:child_view];
    [child_window makeFirstResponder:child_view];
    [NSApp sendEvent:key_event(child_window,NSEventTypeKeyDown,' ',49)];
    [NSApp sendEvent:key_event(child_window,NSEventTypeKeyUp,' ',49)];
    assert(transport_presses==5);
    assert(view->monitor_space_events==0 && child_view->space_events==0);
    [child_view removeFromSuperview];[child_view release];
    [child_window release];

    // 6. Physical Space keyCode (49) with non-space characters (e.g. IME/non-Latin layout) triggers transport.
    [NSApp sendEvent:key_event(view->host_window,NSEventTypeKeyDown,0x3000,49)];
    [NSApp sendEvent:key_event(view->host_window,NSEventTypeKeyUp,0x3000,49)];
    assert(transport_presses==6);
    assert(view->monitor_space_events==0 && view->plugin_view->space_events==0);

    // 7. macOS NSSavePanel / NSOpenPanel dialogs, modified Space, and ordinary keys remain untouched.
    auto* save_panel=[NSSavePanel savePanel];
    [NSApp sendEvent:key_event(save_panel,NSEventTypeKeyDown,' ',49)];
    [NSApp sendEvent:key_event(save_panel,NSEventTypeKeyUp,' ',49)];
    assert(transport_presses==6);
    const int monitor_space_before_shift=view->monitor_space_events;
    [NSApp sendEvent:key_event(view->host_window,NSEventTypeKeyDown,' ',49,NSEventModifierFlagShift)];
    [NSApp sendEvent:key_event(view->host_window,NSEventTypeKeyUp,' ',49,NSEventModifierFlagShift)];
    assert(transport_presses==6);
    assert(view->monitor_space_events==monitor_space_before_shift+2);
    [NSApp sendEvent:key_event(view->host_window,NSEventTypeKeyDown,' ',49,NSEventModifierFlagCommand)];
    [NSApp sendEvent:key_event(view->host_window,NSEventTypeKeyUp,' ',49,NSEventModifierFlagCommand)];
    assert(transport_presses==6);
    const int monitor_other_before=view->monitor_other_events;
    [NSApp sendEvent:key_event(view->host_window,NSEventTypeKeyDown,'a',0)];
    [NSApp sendEvent:key_event(view->host_window,NSEventTypeKeyUp,'a',0)];
    assert(transport_presses==6);
    assert(view->monitor_other_events==monitor_other_before+2);

    // 8. Closing the editor cleanly removes hooks, local monitor, and focus observer.
    [view->host_window setDelegate:nil];
    [rogue_delegate release];
    assert(editor.close());
    auto* app=static_cast<HexVSTEditorApplication*>(NSApp);
    assert(app->transport_space_hook.intercept==nullptr);
    [NSApp sendEvent:space_down];
    [NSApp sendEvent:space_up];
    assert(transport_presses==6);

    // Reusing a worker must also establish a new boundary for its second panel.
    view->addRef();
    assert(editor.open(view,false)==EditorState::Open);
    [NSApp sendEvent:key_event(view->host_window,NSEventTypeKeyDown,' ',49,0,false,[space_down timestamp])];
    assert(transport_presses==6);
    [NSApp sendEvent:key_event(view->host_window,NSEventTypeKeyDown,' ',49)];
    [NSApp sendEvent:key_event(view->host_window,NSEventTypeKeyUp,' ',49)];
    assert(transport_presses==7);
    assert(editor.close());
    view->release();
}

@interface HexFixturePopupWindow : NSWindow {
@public
    int order_front_calls;
}
@end
@implementation HexFixturePopupWindow
- (void)orderFront:(id)sender {
    ++order_front_calls;
    [super orderFront:sender];
}
@end

static void assert_above(NSWindow* front,NSWindow* back) {
    auto* order=[NSWindow windowNumbersWithOptions:0];
    const auto a=[order indexOfObject:@([front windowNumber])];
    const auto b=[order indexOfObject:@([back windowNumber])];
    assert(b!=NSNotFound && a<b);
}

static void check_plugin_popup_order() {
    class PopupHostView final : public IPlugView {
        std::atomic<uint32> refs{1};
    public:
        NSWindow* host_window=nil;
        tresult PLUGIN_API queryInterface(const TUID,void** out) override {
            if(out) *out=nullptr;
            return kNoInterface;
        }
        uint32 PLUGIN_API addRef() override { return ++refs; }
        uint32 PLUGIN_API release() override {
            const auto left=--refs;
            if(!left) delete this;
            return left;
        }
        tresult PLUGIN_API isPlatformTypeSupported(FIDString type) override {
            return type && !std::strcmp(type,kPlatformTypeNSView)?kResultOk:kResultFalse;
        }
        tresult PLUGIN_API attached(void* parent,FIDString) override {
            host_window=[static_cast<NSView*>(parent) window];
            return kResultOk;
        }
        tresult PLUGIN_API removed() override { return kResultOk; }
        tresult PLUGIN_API onWheel(float) override { return kNotImplemented; }
        tresult PLUGIN_API onKeyDown(char16,int16,int16) override { return kResultFalse; }
        tresult PLUGIN_API onKeyUp(char16,int16,int16) override { return kResultFalse; }
        tresult PLUGIN_API getSize(ViewRect* rect) override {
            if(!rect) return kInvalidArgument;
            *rect=ViewRect(0,0,320,200);
            return kResultOk;
        }
        tresult PLUGIN_API onFocus(TBool) override { return kResultOk; }
        tresult PLUGIN_API setFrame(IPlugFrame*) override { return kResultOk; }
        tresult PLUGIN_API canResize() override { return kResultFalse; }
        tresult PLUGIN_API checkSizeConstraint(ViewRect*) override { return kResultFalse; }
        tresult PLUGIN_API onSize(ViewRect*) override { return kResultOk; }
    };

    EditorWindow editor(0);
    auto* view=new PopupHostView();
    view->addRef();
    const auto opened=editor.open(view,false);
    assert(opened && *opened==EditorState::Open);
    assert(view->host_window!=nil && [view->host_window isKindOfClass:[HexVSTEditorPanel class]]);
    auto* panel=static_cast<HexVSTEditorPanel*>(view->host_window);
    auto* app=static_cast<HexVSTEditorApplication*>(NSApp);
    assert(app->editor_panel==panel);
    assert([panel level]==NSFloatingWindowLevel);
    assert(!has_visible_plugin_popup(panel));

    // A fresh helper can be active while its nonactivating panel is not key.
    // Observe the click before AppKit monitors or menu tracking can consume it.
    auto* fixture=static_cast<HexFixtureApp*>(NSApp);
    auto click=[&](NSWindow* target,bool nested) {
        fixture->click_target=target;
        auto* down=[NSEvent mouseEventWithType:NSEventTypeLeftMouseDown
            location:NSMakePoint(40,40) modifierFlags:0 timestamp:0 windowNumber:[target windowNumber]
            context:nil eventNumber:1 clickCount:1 pressure:1];
        [NSApp postEvent:down atStart:YES];
        if(nested) {
            // A plug-in tracking loop can take the click before the worker pump.
            auto next=[](BOOL dequeue) {
                return [NSApp nextEventMatchingMask:NSEventMaskLeftMouseDown
                    untilDate:[NSDate distantPast] inMode:NSEventTrackingRunLoopMode dequeue:dequeue];
            };
            assert([next(NO) window]==target && ![panel isKeyWindow]);
            auto* event=next(YES);
            assert([event window]==target);
            [NSApp sendEvent:event];
        } else {
            assert(editor.pump(false,[] {}));
        }
        assert(!fixture->click_target);
        return fixture->panel_key_at_dispatch;
    };
    assert(![panel isKeyWindow]);
    assert(click(panel,true));
    [panel resignKeyWindow];
    assert(click(panel,false));

    // A plug-in can reassert its native level on every tracking pass.
    // The host must keep it clickable without starting an ordering loop.
    // Keep these interactive menus over the editor even when AppKit centered
    // it on a display whose origin is not (0,0).
    const auto host=[panel frame];
    auto menu_rect=[host](CGFloat x,CGFloat y,CGFloat width,CGFloat height) {
        return NSMakeRect(NSMinX(host)+x,NSMinY(host)+y,width,height);
    };
    auto* normal_popup=[[HexFixturePopupWindow alloc] initWithContentRect:menu_rect(20,20,160,120)
        styleMask:NSWindowStyleMaskBorderless backing:NSBackingStoreBuffered defer:NO];
    [normal_popup setLevel:NSNormalWindowLevel];
    [normal_popup orderFrontRegardless];
    assert([normal_popup isVisible] && normal_popup->order_front_calls==0);
    assert(has_visible_plugin_popup(panel));
    [panel resignKeyWindow];
    // A menu click must not re-key its parent in either event loop.
    assert(!click(normal_popup,true));
    assert(!click(normal_popup,false));
    for(int pass=0;pass<8;++pass) {
        if([normal_popup level]!=NSNormalWindowLevel) [normal_popup setLevel:NSNormalWindowLevel];
        assert(editor.pump(false,[] {}));
    }
    assert(normal_popup->order_front_calls==0);
    assert([normal_popup level]==NSNormalWindowLevel);
    assert_above(normal_popup,panel);

    // A menu that adjusts its level in response to its owner must settle.
    // Once the panel yields, lifting the menu must not lift the panel too.
    for(int pass=0;pass<6;++pass) {
        const auto level=[panel level]==NSNormalWindowLevel
            ? NSFloatingWindowLevel+1 : NSNormalWindowLevel;
        [normal_popup setLevel:level];
        assert(editor.pump(false,[] {}));
        assert([normal_popup level]==level && normal_popup->order_front_calls==0);
        assert_above(normal_popup,panel);
        assert([panel level]==NSNormalWindowLevel);
    }
    [normal_popup setLevel:NSNormalWindowLevel];
    assert(editor.pump(false,[] {}));

    // Nested tracking preserves the plug-in's own submenu stacking.
    auto* submenu_popup=[[HexFixturePopupWindow alloc] initWithContentRect:menu_rect(180,20,140,90)
        styleMask:NSWindowStyleMaskBorderless backing:NSBackingStoreBuffered defer:NO];
    [submenu_popup setLevel:NSFloatingWindowLevel];
    [submenu_popup orderFrontRegardless];
    assert(submenu_popup->order_front_calls==0);
    // Simulate a nested modal loop polling nextEventMatchingMask:.
    (void)[NSApp nextEventMatchingMask:NSEventMaskAny untilDate:[NSDate distantPast]
                                inMode:NSDefaultRunLoopMode dequeue:YES];
    assert([submenu_popup level]==NSFloatingWindowLevel);
    assert(submenu_popup->order_front_calls==0 && normal_popup->order_front_calls==0);
    assert_above(submenu_popup,normal_popup);
    assert_above(normal_popup,panel);
    [normal_popup orderOut:nil];
    assert(editor.pump(false,[] {}));
    assert_above(submenu_popup,panel);

    assert([panel level]==NSNormalWindowLevel);
    [submenu_popup orderOut:nil];
    assert(editor.pump(false,[] {}));
    assert([panel level]==NSFloatingWindowLevel);

    // Ordering the panel front must not cover existing same-level menus.
    [submenu_popup orderFrontRegardless];
    auto* late_popup=[[HexFixturePopupWindow alloc] initWithContentRect:menu_rect(40,40,120,80)
        styleMask:NSWindowStyleMaskBorderless backing:NSBackingStoreBuffered defer:NO];
    [late_popup setLevel:NSFloatingWindowLevel];
    [late_popup orderFrontRegardless];
    [panel orderFront:nil];
    assert([late_popup level]==NSFloatingWindowLevel);
    assert(late_popup->order_front_calls==0);
    assert_above(late_popup,panel);
    assert_above(submenu_popup,panel);
    [late_popup orderOut:nil];
    [submenu_popup orderOut:nil];
    assert(editor.pump(false,[] {}));
    assert([panel level]==NSFloatingWindowLevel);
    assert(!has_visible_plugin_popup(panel));

    // A mouse-transparent decoration can outlive a menu or appear and
    // disappear as the pointer crosses rows. It must not move the panel.
    [normal_popup setIgnoresMouseEvents:YES];
    [normal_popup orderFrontRegardless];
    assert(editor.pump(false,[] {}));
    assert(!has_visible_plugin_popup(panel));
    assert([panel level]==NSFloatingWindowLevel);
    [normal_popup orderOut:nil];
    [normal_popup setIgnoresMouseEvents:NO];

    // Titled dialogs retain their elevation. Background surfaces, hidden
    // windows, tiny windows and file pickers do not affect panel ordering.
    [normal_popup setLevel:NSNormalWindowLevel-1];
    [normal_popup orderFrontRegardless];
    auto* aux_dialog=[[HexFixturePopupWindow alloc] initWithContentRect:NSMakeRect(60,60,260,160)
        styleMask:NSWindowStyleMaskTitled|NSWindowStyleMaskClosable
          backing:NSBackingStoreBuffered defer:NO];
    [aux_dialog setLevel:NSNormalWindowLevel];
    [aux_dialog orderFrontRegardless];
    auto* hidden_popup=[[HexFixturePopupWindow alloc] initWithContentRect:NSMakeRect(10,10,100,80)
        styleMask:NSWindowStyleMaskBorderless backing:NSBackingStoreBuffered defer:NO];
    [hidden_popup setLevel:NSNormalWindowLevel];
    auto* tiny_window=[[HexFixturePopupWindow alloc] initWithContentRect:NSMakeRect(0,0,1,1)
        styleMask:NSWindowStyleMaskBorderless backing:NSBackingStoreBuffered defer:NO];
    [tiny_window setLevel:NSNormalWindowLevel];
    [tiny_window orderFrontRegardless];
    auto* save_panel=[NSSavePanel savePanel];
    const auto save_level=[save_panel level];
    sync_editor_window_order(panel);
    assert([panel level]==NSFloatingWindowLevel);
    assert([normal_popup level]==NSNormalWindowLevel-1);
    assert([aux_dialog level]==[panel level]+1 && [aux_dialog level]<NSPopUpMenuWindowLevel);
    assert(aux_dialog->order_front_calls==1);
    assert([hidden_popup level]==NSNormalWindowLevel && hidden_popup->order_front_calls==0);
    assert([tiny_window level]==NSNormalWindowLevel && tiny_window->order_front_calls==0);
    assert([save_panel level]==save_level);

    [tiny_window orderOut:nil];[tiny_window release];
    [hidden_popup release];
    [aux_dialog orderOut:nil];[aux_dialog release];
    [late_popup release];
    [submenu_popup release];
    [normal_popup orderOut:nil];[normal_popup release];
    assert(!has_visible_plugin_popup(panel));

    // The application outlives the editor and must not call it after close.
    assert(editor.close());
    assert(app->editor_panel==nil && !app->prepare_editor_click);
    view->release();
}

int main() {
    @autoreleasepool {
        [HexFixtureApp sharedApplication];
        check_modal_editor_observation();
        check_floating_panel();
        check_remote_surface_order();
        check_editor_placement();
        check_editor_handoff_resize();
        check_deferred_editor_size();
        ResizeView fixed(nullptr);
        assert(!(EditorFrame::window_style(fixed)&NSWindowStyleMaskResizable));
        fixed.resizable=true;
        const auto style=EditorFrame::window_style(fixed);
        assert(style&NSWindowStyleMaskResizable);
        check_focus(NSWindowStyleMaskTitled|NSWindowStyleMaskClosable);
        check_focus(style);
        check_keys();
        check_transport_space();
        check_printable_keys();
        check_reentrant_keys();
        check_plugin_cannot_steal_transport_space();
        check_solo_keys_after_plugin();
        check_plugin_popup_order();
        auto* window=[[NSWindow alloc] initWithContentRect:NSMakeRect(40,60,320,240)
            styleMask:style
            backing:NSBackingStoreBuffered defer:NO];
        assert(window && ![window isVisible]);
        ResizeView view(window);
        EditorFrame host(window,&view);
        auto* delegate=[[HexVSTEditorResizeDelegate alloc] initWithEditorFrame:&host];
        [window setDelegate:delegate];
        const auto original=[window frame];
        ViewRect requested(0,0,480,320);
        assert(host.resizeView(&view,&requested)==kInvalidArgument);
        assert(view.calls==1);
        assert(NSEqualRects([window frame],original));

        view.accepts=true;
        assert(host.resizeView(&view,&requested)==kResultOk);
        assert(view.calls==2);
        assert(NSEqualSizes([[window contentView] bounds].size,NSMakeSize(480,320)));
        const auto accepted=[window frame];
        assert(NSMinX(accepted)==NSMinX(original) && NSMaxY(accepted)==NSMaxY(original));
        assert(host.resizeView(&view,&requested)==kResultOk);
        ViewRect invalid(0,0,4097,320);
        assert(host.resizeView(&view,&invalid)==kInvalidArgument);
        assert(view.calls==2 && view.constraints==0 && NSEqualRects([window frame],accepted));

        const auto size_for=[window](int width,int height) {
            return [window frameRectForContentRect:NSMakeRect(0,0,width,height)].size;
        };
        // setFrame:display: only emits the did-resize callback.
        // Supply the live-drag proposal to the delegate before applying it.
        auto proposed=[window frame];
        proposed.size=[delegate windowWillResize:window toSize:size_for(700,400)];
        [window setFrame:proposed display:NO];
        assert(view.constraints==1 && view.calls==3);
        assert(NSEqualSizes([[window contentView] bounds].size,NSMakeSize(600,400)));

        view.accepts=false;
        proposed=[window frame];
        proposed.size=[delegate windowWillResize:window toSize:size_for(500,300)];
        [window setFrame:proposed display:NO];
        assert(view.constraints==2 && view.calls==4);
        assert(NSEqualSizes([[window contentView] bounds].size,NSMakeSize(600,400)));

        view.accepts=true;
        proposed=[window frame];
        proposed.size=[delegate windowWillResize:window toSize:size_for(500,300)];
        [window setFrame:proposed display:NO];
        assert(view.constraints==3 && view.calls==5);
        assert(NSEqualSizes([[window contentView] bounds].size,NSMakeSize(500,300)));

        [window setDelegate:nil];
        [delegate release];
        host.invalidate();
        [window release];
    }
    // EditorWindow::close() tolerates view->removed() != kResultOk and
    // view->setFrame(nullptr) != kResultOk without quarantining or failing.
    {
        class NonOkCloseView final : public IPlugView {
            std::atomic<uint32> refs{1};
            tresult removed_result;
        public:
            int removed_calls=0, unset_frame_calls=0;
            explicit NonOkCloseView(tresult result):removed_result(result) {}
            tresult PLUGIN_API queryInterface(const TUID,void** out) override {
                if(out) *out=nullptr;
                return kNoInterface;
            }
            uint32 PLUGIN_API addRef() override { return ++refs; }
            uint32 PLUGIN_API release() override {
                const auto left=--refs;
                if(!left) delete this;
                return left;
            }
            tresult PLUGIN_API isPlatformTypeSupported(FIDString type) override {
                return type && !std::strcmp(type,kPlatformTypeNSView)?kResultOk:kResultFalse;
            }
            tresult PLUGIN_API attached(void*,FIDString) override { return kResultOk; }
            tresult PLUGIN_API removed() override { ++removed_calls; return removed_result; }
            tresult PLUGIN_API onWheel(float) override { return kNotImplemented; }
            tresult PLUGIN_API onKeyDown(char16,int16,int16) override { return kResultFalse; }
            tresult PLUGIN_API onKeyUp(char16,int16,int16) override { return kResultFalse; }
            tresult PLUGIN_API getSize(ViewRect* rect) override {
                if(!rect) return kInvalidArgument;
                *rect=ViewRect(0,0,320,200);
                return kResultOk;
            }
            tresult PLUGIN_API onFocus(TBool) override { return kResultOk; }
            tresult PLUGIN_API setFrame(IPlugFrame* f) override {
                if(!f) { ++unset_frame_calls; return kNotImplemented; }
                return kResultOk;
            }
            tresult PLUGIN_API canResize() override { return kResultFalse; }
            tresult PLUGIN_API checkSizeConstraint(ViewRect*) override { return kResultFalse; }
            tresult PLUGIN_API onSize(ViewRect*) override { return kResultOk; }
        };
        for(tresult result : {kResultFalse, kNotImplemented}) {
            EditorWindow editor(0);
            auto* view=new NonOkCloseView(result);
            view->addRef(); // keep test handle alive to inspect counters
            const auto opened=editor.open(view,false);
            assert(opened && *opened==EditorState::Open);
            assert(editor.close());
            assert(!editor.is_open());
            assert(view->removed_calls==1);
            assert(view->unset_frame_calls==1);
            view->release();
        }
    }
    // Non-activating open/reopen suppresses plug-in attached() focus theft and
    // restores normal user-click key focusability once ordered front.
    {
        class FocusStealingAttachView final : public IPlugView {
            std::atomic<uint32> refs{1};
        public:
            NSWindow* observed_window=nil;
            bool saw_suppressed_key_in_attached=false;
            bool saw_suppressed_main_in_attached=false;
            bool remained_hidden_and_unkey_in_attached=false;
            tresult PLUGIN_API queryInterface(const TUID,void** out) override {
                if(out) *out=nullptr;
                return kNoInterface;
            }
            uint32 PLUGIN_API addRef() override { return ++refs; }
            uint32 PLUGIN_API release() override {
                const auto left=--refs;
                if(!left) delete this;
                return left;
            }
            tresult PLUGIN_API isPlatformTypeSupported(FIDString type) override {
                return type && !std::strcmp(type,kPlatformTypeNSView)?kResultOk:kResultFalse;
            }
            tresult PLUGIN_API attached(void* parent,FIDString) override {
                auto* nsview=static_cast<NSView*>(parent);
                observed_window=[nsview window];
                if(observed_window) {
                    saw_suppressed_key_in_attached=![observed_window canBecomeKeyWindow];
                    saw_suppressed_main_in_attached=![observed_window canBecomeMainWindow];
                    [observed_window makeKeyAndOrderFront:nil];
                    [observed_window makeKeyWindow];
                    [observed_window orderFront:nil];
                    remained_hidden_and_unkey_in_attached=
                        ![observed_window isVisible] && ![observed_window isKeyWindow];
                }
                return kResultOk;
            }
            tresult PLUGIN_API removed() override { return kResultOk; }
            tresult PLUGIN_API onWheel(float) override { return kNotImplemented; }
            tresult PLUGIN_API onKeyDown(char16,int16,int16) override { return kResultFalse; }
            tresult PLUGIN_API onKeyUp(char16,int16,int16) override { return kResultFalse; }
            tresult PLUGIN_API getSize(ViewRect* rect) override {
                if(!rect) return kInvalidArgument;
                *rect=ViewRect(0,0,320,200);
                return kResultOk;
            }
            tresult PLUGIN_API onFocus(TBool) override { return kResultOk; }
            tresult PLUGIN_API setFrame(IPlugFrame*) override { return kResultOk; }
            tresult PLUGIN_API canResize() override { return kResultFalse; }
            tresult PLUGIN_API checkSizeConstraint(ViewRect*) override { return kResultFalse; }
            tresult PLUGIN_API onSize(ViewRect*) override { return kResultOk; }
        };
        EditorWindow editor(0);
        auto* view=new FocusStealingAttachView();
        view->addRef();
        const auto opened=editor.open(view,false);
        assert(opened && *opened==EditorState::Open);
        assert(view->observed_window!=nil);
        assert(view->saw_suppressed_key_in_attached);
        assert(view->saw_suppressed_main_in_attached);
        assert(view->remained_hidden_and_unkey_in_attached);
        assert(editor.is_open());
        assert(![view->observed_window isKeyWindow]);
        assert([view->observed_window canBecomeKeyWindow]);
        assert(editor.close());
        view->release();
    }
}
