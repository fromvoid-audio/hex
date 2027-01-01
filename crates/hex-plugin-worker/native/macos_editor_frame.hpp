// Main-lane AppKit window for the original isolated instance's SDK view.
#pragma once
#import <AppKit/AppKit.h>
#include "pluginterfaces/gui/iplugview.h"
#include "pluginterfaces/base/keycodes.h"
#include "macos_editor_position.hpp"
#include <algorithm>
#include <array>
#include <atomic>
#include <chrono>
#include <cstdint>
#include <cstring>
#include <functional>
#include <limits>
#include <optional>
#include <new>
#include <libproc.h>
#include <os/log.h>
#include <unistd.h>

namespace hex_instance {
using namespace Steinberg;
enum class EditorState : uint8_t { Closed, Open, Unavailable, GestureActive=4 };

struct TransportSpaceHook {
    bool (*intercept)(void* context,NSEvent* event)=nullptr;
    void* context=nullptr;
};

// One byte on the helper-to-parent half of the cancellation socket. The values
// match `hex_plugin_host::EditorShortcut`.
enum class EditorShortcut : uint8_t {
    None=0, TransportToggle=1, SoloIsolate=2, SoloToggle=3, SoloClearAll=4, SoloToggleLock=5
};

// Receives a key press that no plug-in view used.
struct UnusedKeyHook {
    bool (*handle)(void* context,NSEvent* event)=nullptr;
    void* context=nullptr;
};

inline bool is_solo_key(NSEvent* event) {
    NSString* characters=[event charactersIgnoringModifiers];
    if([characters length]==0) return false;
    if([characters caseInsensitiveCompare:@"s"]==NSOrderedSame) return true;
    // A non-Latin layout has no S character, so use the key in the S position.
    return [event keyCode]==1 && [characters characterAtIndex:0]>0x7f;
}

inline EditorShortcut solo_shortcut(NSEvent* event) {
    if(!event || [event type]!=NSEventTypeKeyDown || !is_solo_key(event)) return EditorShortcut::None;
    const auto flags=[event modifierFlags];
    if(flags&(NSEventModifierFlagCommand|NSEventModifierFlagControl|
              NSEventModifierFlagFunction|NSEventModifierFlagHelp))
        return EditorShortcut::None;
    const bool option=flags&NSEventModifierFlagOption;
    if(flags&NSEventModifierFlagShift)
        return option?EditorShortcut::SoloToggleLock:EditorShortcut::SoloToggle;
    return option?EditorShortcut::SoloClearAll:EditorShortcut::SoloIsolate;
}

inline bool is_plain_transport_space(NSEvent* event) {
    if(!event) return false;
    const auto type=[event type];
    if(type!=NSEventTypeKeyDown && type!=NSEventTypeKeyUp) return false;
    const auto flags=[event modifierFlags];
    if(flags&(NSEventModifierFlagShift|NSEventModifierFlagOption|
              NSEventModifierFlagCommand|NSEventModifierFlagControl|
              NSEventModifierFlagFunction|NSEventModifierFlagHelp))
        return false;
    return [event keyCode]==49 || [[event charactersIgnoringModifiers] isEqualToString:@" "];
}

inline bool is_mouse_down(NSEventType type) {
    return type==NSEventTypeLeftMouseDown ||
        type==NSEventTypeRightMouseDown ||
        type==NSEventTypeOtherMouseDown;
}

inline bool is_eligible_plugin_auxiliary_window(NSWindow* candidate,NSWindow* panel) {
    if(!candidate || candidate==panel || ![candidate isVisible]) return false;
    // A mouse-transparent decoration (such as a menu shadow) cannot take a click.
    if([candidate ignoresMouseEvents] || [candidate isKindOfClass:[NSSavePanel class]] ||
       [candidate isSheet] || [candidate parentWindow]!=nil)
        return false;
    const auto frame=[candidate frame];
    return NSWidth(frame)>=2.0 && NSHeight(frame)>=2.0;
}

inline bool is_plugin_popup_window(NSWindow* candidate,NSWindow* panel) {
    return is_eligible_plugin_auxiliary_window(candidate,panel) &&
        ([candidate styleMask]&NSWindowStyleMaskTitled)==0;
}

inline bool has_visible_plugin_popup(NSWindow* panel) {
    if(!panel || !NSApp || ![panel isVisible] || ![NSThread isMainThread]) return false;
    for(NSWindow* other in [NSApp windows]) {
        if(is_plugin_popup_window(other,panel)) return true;
    }
    return false;
}

// Ignore transient surfaces left on another display when ordering the panel.
// An overlapping menu still matters when the panel straddles two displays.
inline bool shares_editor_display(NSWindow* popup,NSWindow* panel) {
    NSScreen* screen=[panel screen];
    if(!screen) return true;
    const auto frame=[popup frame];
    return NSIntersectsRect(frame,[screen frame]) || NSIntersectsRect(frame,[panel frame]);
}

// A plug-in can restore its menu's level during tracking. Raising it from
// the event pump then creates a feedback loop. Yield the host panel instead,
// preserving the plug-in's ordering of menus and submenus.
inline void sync_editor_window_order(NSPanel* panel) {
    if(!panel || !NSApp || ![panel isVisible] || ![NSThread isMainThread]) return;
    static thread_local bool syncing_order=false;
    if(syncing_order) return;
    syncing_order=true;
    NSArray<NSWindow*>* windows=[[NSApp windows] copy];
    struct ScopeGuard {
        bool& active;
        NSArray<NSWindow*>* snapshot;
        ~ScopeGuard() { [snapshot release];active=false; }
    } guard{syncing_order,windows};
    std::optional<NSInteger> lowest_popup;
    for(NSWindow* other in windows) {
        if(!is_eligible_plugin_auxiliary_window(other,panel)) continue;
        if([other styleMask]&NSWindowStyleMaskTitled) {
            if([other level]<NSFloatingWindowLevel) {
                [other setLevel:NSFloatingWindowLevel+1];
                [other orderFront:nil];
            }
        } else if(shares_editor_display(other,panel)) {
            // Background surfaces must never pull the editor behind Hex.
            const NSInteger candidate=[other level];
            if(candidate>=NSNormalWindowLevel && (!lowest_popup || candidate<*lowest_popup))
                lowest_popup=candidate;
        }
    }
    // A menu may follow its owner's level. Only yield downward during
    // tracking, even when the menu rises or a submenu replaces its parent.
    // Restore floating order once the last interactive popup disappears.
    const NSInteger current=[panel level];
    if(lowest_popup && *lowest_popup>current) return;
    const NSInteger level=lowest_popup.value_or(NSFloatingWindowLevel);
    if(current!=level) [panel setLevel:level];
    if(!lowest_popup) return;

    // AppKit lists the active space front to back. Only move the panel if
    // it actually covers a menu, just behind the backmost such menu.
    NSArray<NSNumber*>* order=[NSWindow windowNumbersWithOptions:0];
    if(!order) return;
    const auto index=[order indexOfObject:@([panel windowNumber])];
    if(index==NSNotFound) return;
    for(NSUInteger i=[order count];i>index+1;--i) {
        NSWindow* other=[NSApp windowWithWindowNumber:[order[i-1] integerValue]];
        if(is_plugin_popup_window(other,panel) && [other level]==level &&
           shares_editor_display(other,panel)) {
            [panel orderWindow:NSWindowBelow relativeTo:[other windowNumber]];
            break;
        }
    }
}

class EditorFrame final : public IPlugFrame {
    static constexpr uint64_t HOST_OWNED_BIT=uint64_t{1}<<63;
    static constexpr uint64_t REF_COUNT_MASK=0xffffffffULL;
    std::atomic<uint64_t> ref_state{HOST_OWNED_BIT|1ULL};
    NSWindow* window;
    IPlugView* view;
    NSSize accepted_size;
    bool resizing=false,focused=false;
    std::optional<NSTimeInterval> transport_ready_since;
    // 0 = no down, 1 = AppKit, 2 = SDK, 3 = reentrant SDK plus AppKit, 4 = Hex transport.
    std::array<uint8_t,128> key_owners{};
    std::array<int16,128> key_values{};
    std::array<char16,128> key_characters{};
    std::array<uint64_t,128> key_serials{};
    uint64_t focus_epoch=0;
public:
    EditorFrame(NSWindow* parent,IPlugView* editor):window(parent),view(editor),
        accepted_size([[parent contentView] bounds].size) {}
    void begin_transport_input() {
        transport_ready_since=[[NSProcessInfo processInfo] systemUptime];
    }
    // False for a key queued before this panel opened.
    bool pressed_since_open(NSEvent* event) const {
        return transport_ready_since && [event timestamp]>=*transport_ready_since;
    }
    void invalidate() { ++focus_epoch;key_owners.fill(0);window=nil;view=nullptr; }
    void focus_changed(bool active) {
        if(![NSThread isMainThread] || !window || !view || focused==active) return;
        focused=active;
        ++focus_epoch;
        if(!active) key_owners.fill(0);
        view->onFocus(active);
    }
    bool try_reserve_transport_space(NSEvent* event,bool* transport_press,
                                     bool require_focused_window) {
        if(transport_press) *transport_press=false;
        if(![NSThread isMainThread] || !window || !view || !event) return false;
        const auto type=[event type];
        if(type!=NSEventTypeKeyDown && type!=NSEventTypeKeyUp) return false;
        if(require_focused_window && (!focused || [event window]!=window)) return false;
        if(!require_focused_window && [[event window] isKindOfClass:[NSSavePanel class]])
            return false;
        const auto code=[event keyCode];
        if(code>=key_owners.size()) return false;
        auto& owner=key_owners[code];
        // AppKit can deliver a queued key after a new panel opens. Compare the
        // event's uptime with this panel's, before changing either half of a
        // key pair. An old down may have no up, or an old up may follow a new down.
        if(!pressed_since_open(event))
            return owner==4 || (!owner && is_plain_transport_space(event));
        if(owner==4) {
            if(type==NSEventTypeKeyUp) { owner=0;++key_serials[code]; }
            return true;
        }
        if(!owner && is_plain_transport_space(event)) {
            if(type==NSEventTypeKeyDown && ![event isARepeat]) {
                owner=4;++key_serials[code];
                if(transport_press) *transport_press=true;
            }
            return true;
        }
        return false;
    }
    // Unambiguous ASCII may be offered to the SDK when the responder is not a
    // text input client. Composition and other text remain with AppKit.
    bool handle_key_event(NSEvent* event,bool* transport_press=nullptr) {
        if(transport_press) *transport_press=false;
        if(![NSThread isMainThread] || !window || !view || !focused ||
           [event window]!=window || ([event type]!=NSEventTypeKeyDown &&
                                      [event type]!=NSEventTypeKeyUp)) return false;
        const auto code=[event keyCode];
        if(code>=key_owners.size()) return false;
        auto& owner=key_owners[code];
        const auto flags=[event modifierFlags];
        if(transport_press && try_reserve_transport_space(event,transport_press,true))
            return true;
        if(owner==4) {
            if([event type]==NSEventTypeKeyUp) { owner=0;++key_serials[code]; }
            return true;
        }
        if([event type]==NSEventTypeKeyUp && !owner) return false;
        // An unhandled down gives the complete pair, including repeats and
        // release, to AppKit. Never offer those later events to both owners.
        if(owner==1) {
            if([event type]==NSEventTypeKeyUp) { owner=0;++key_serials[code]; }
            return false;
        }
        const auto key_epoch=focus_epoch;
        const auto key_serial=key_serials[code];
        const auto appkit_pair=[&] {
            // Even an unrepresentable initial down owns its repeats and up.
            // A responder may reenter and admit a separate SDK pair first.
            if(key_epoch==focus_epoch) {
                if(!owner) { owner=1;++key_serials[code]; }
                else if(owner==2 && key_serial!=key_serials[code]) {
                    owner=3;++key_serials[code];
                }
            }
            return false;
        };
        const int16 modifiers=(flags&NSEventModifierFlagShift?kShiftKey:0) |
            (flags&NSEventModifierFlagOption?kAlternateKey:0) |
            (flags&NSEventModifierFlagCommand?kCommandKey:0) |
            (flags&NSEventModifierFlagControl?kControlKey:0);
        if(owner==3) {
            // One physical release closes two separately admitted logical pairs.
            // Clear custody before entering plug-in code, which can reenter.
            if([event type]==NSEventTypeKeyUp) {
                const auto key=key_values[code];
                const auto character=key_characters[code];
                owner=0;++key_serials[code];
                view->onKeyUp(character,key,modifiers);
            }
            return false;
        }
        if([event type]==NSEventTypeKeyUp) {
            // The original down already selected the SDK. A text responder
            // is not consulted for release and cannot reenter before it.
            const auto key=key_values[code];
            const auto character=key_characters[code];
            owner=0;++key_serials[code];
            view->onKeyUp(character,key,modifiers);
            return true;
        }
        id responder=[window firstResponder];
        const bool text_responder=[responder respondsToSelector:@selector(hasMarkedText)];
        if(key_epoch!=focus_epoch || key_serial!=key_serials[code]) return appkit_pair();
        int16 key=owner?key_values[code]:0;
        char16 character=owner?key_characters[code]:0;
        if(owner==2 && character && [event type]==NSEventTypeKeyDown) {
            NSString* typed=[event characters];
            const bool ascii=[typed length]==1 && [typed characterAtIndex:0]>=0x20 &&
                [typed characterAtIndex:0]<=0x7e;
            if(text_responder || (flags&NSEventModifierFlagOption) || !ascii) {
                // End the SDK's logical pair before handing this repeat and
                // its physical release to AppKit's text input system.
                owner=0;
                const auto serial=++key_serials[code];
                const auto epoch=focus_epoch;
                view->onKeyUp(character,key,modifiers);
                if(epoch==focus_epoch) {
                    if(serial==key_serials[code] || owner==0) {
                        owner=1;++key_serials[code];
                    } else if(owner==2) {
                        owner=3;++key_serials[code];
                    }
                }
                return false;
            }
            character=[typed characterAtIndex:0];
        }
        if(!owner) {
            NSString* characters=[event charactersIgnoringModifiers];
            if([characters length]!=1) return appkit_pair();
            const unichar unmodified=[characters characterAtIndex:0];
            key=nontext_key(unmodified);
            if(!key && !text_responder && !(flags&NSEventModifierFlagOption))
                key=text_control_key(unmodified);
            if(!key) {
                // A text client owns even the first composing keystroke, before
                // hasMarkedText becomes true. Option/dead keys and multi-unit
                // or non-ASCII text likewise stay with the native input system.
                if(text_responder || (flags&NSEventModifierFlagOption)) return appkit_pair();
                NSString* typed=[event characters];
                if([typed length]!=1) return appkit_pair();
                character=[typed characterAtIndex:0];
                if(character<0x20 || character>0x7e) return appkit_pair();
                const auto upper=unmodified>='a' && unmodified<='z'?
                    unmodified-('a'-'A'):unmodified;
                key=CharToVirtualKeyCode(upper);
            }
        }
        const bool marked=text_responder && [(id<NSTextInputClient>)responder hasMarkedText];
        if(key_epoch!=focus_epoch || key_serial!=key_serials[code]) return appkit_pair();
        if(marked && !owner) return appkit_pair();
        const auto previous_owner=owner;
        const auto epoch=focus_epoch;
        const auto serial=key_serials[code];
        const auto handled=view->onKeyDown(character,key,modifiers)==kResultTrue;
        // Foreign code can enter AppKit and change focus or dispatch the
        // same physical key before returning. Do not restore an obsolete
        // owner over that newer state.
        if(epoch!=focus_epoch || serial!=key_serials[code])
            return previous_owner==2 || handled;
        if(!owner) {
            key_values[code]=key;key_characters[code]=character;
            owner=handled?2:1;++key_serials[code];
        }
        return owner==2;
    }
    static NSWindowStyleMask window_style(IPlugView& editor) {
        auto style=NSWindowStyleMaskTitled|NSWindowStyleMaskClosable;
        if(editor.canResize()==kResultOk) style|=NSWindowStyleMaskResizable;
        return style;
    }
    static bool extent(const ViewRect& rect,NSSize& size) {
        const auto width=int64(rect.right)-rect.left;
        const auto height=int64(rect.bottom)-rect.top;
        if(width<1 || height<1 || width>4096 || height>4096) return false;
        size=NSMakeSize(width,height);
        return true;
    }
    tresult PLUGIN_API queryInterface(const TUID iid,void** out) override {
        if(!out) return kInvalidArgument;
        *out=nullptr;
        if(!iid || (std::memcmp(iid,INLINE_UID_OF(IPlugFrame),16) &&
                    std::memcmp(iid,INLINE_UID_OF(FUnknown),16))) return kNoInterface;
        *out=static_cast<IPlugFrame*>(this);addRef();return kResultOk;
    }
    uint32 PLUGIN_API addRef() override {
        uint64_t state=ref_state.load(std::memory_order_acquire);
        while((state&REF_COUNT_MASK)<std::numeric_limits<uint32>::max()) {
            const uint64_t next=(state&HOST_OWNED_BIT)|((state&REF_COUNT_MASK)+1ULL);
            if(ref_state.compare_exchange_weak(
                   state,next,std::memory_order_acq_rel,std::memory_order_acquire))
                return static_cast<uint32>(next&REF_COUNT_MASK);
        }
        return static_cast<uint32>(state&REF_COUNT_MASK);
    }
    uint32 PLUGIN_API release() override {
        // Floor at 1 while HOST_OWNED_BIT is set in the same atomic word so
        // plugin over-release cannot UAF/double-free and concurrent compliant
        // teardown cannot miss deletion.
        uint64_t state=ref_state.load(std::memory_order_acquire);
        for(;;) {
            const uint32 count=static_cast<uint32>(state&REF_COUNT_MASK);
            const uint32 floor=(state&HOST_OWNED_BIT)?1u:0u;
            if(count<=floor) return count;
            const uint64_t next=(state&HOST_OWNED_BIT)|static_cast<uint64_t>(count-1u);
            if(ref_state.compare_exchange_weak(
                   state,next,std::memory_order_acq_rel,std::memory_order_acquire)) {
                const uint32 left=count-1u;
                if(!left) delete this;
                return left;
            }
        }
    }
    void release_host_owner() {
        uint64_t state=ref_state.load(std::memory_order_acquire);
        while(state&HOST_OWNED_BIT) {
            const uint32 count=static_cast<uint32>(state&REF_COUNT_MASK);
            const uint32 left=count>0?count-1u:0u;
            const uint64_t next=static_cast<uint64_t>(left);
            if(ref_state.compare_exchange_weak(
                   state,next,std::memory_order_acq_rel,std::memory_order_acquire)) {
                if(!left) delete this;
                return;
            }
        }
    }
    tresult PLUGIN_API resizeView(IPlugView* editor,ViewRect* rect) override {
        if(![NSThread isMainThread] || !window || editor!=view || !rect || resizing) return kResultFalse;
        NSSize size{};
        if(!extent(*rect,size)) return kInvalidArgument;
        if(NSEqualSizes(size,[[window contentView] bounds].size)) return kResultOk;
        const auto accepted_frame=[window frame];
        ResizeGuard guard(resizing);
        [window setContentSize:size];
        return notify_size(*rect,accepted_frame);
    }
    NSSize constrain_window_resize(NSSize proposed) {
        if(resizing) return proposed;
        const auto previous=[window frame].size;
        const auto content=[window contentRectForFrameRect:NSMakeRect(0,0,proposed.width,proposed.height)];
        ViewRect rect{};
        if(!view || !content_rectangle(content.size,rect)) return previous;
        tresult result=kResultFalse;
        {
            ResizeGuard guard(resizing);
            result=view->checkSizeConstraint(&rect);
        }
        NSSize size{};
        if(result!=kResultOk || !extent(rect,size)) return previous;
        return [window frameRectForContentRect:NSMakeRect(0,0,size.width,size.height)].size;
    }
    void window_did_resize() {
        if(!view || resizing) return;
        const auto size=[[window contentView] bounds].size;
        if(NSEqualSizes(size,accepted_size)) return;
        const auto current=[window frame];
        auto rollback=[window frameRectForContentRect:NSMakeRect(0,0,accepted_size.width,accepted_size.height)];
        rollback.origin=NSMakePoint(NSMinX(current),NSMaxY(current)-NSHeight(rollback));
        ViewRect rect{};
        ResizeGuard guard(resizing);
        if(content_rectangle(size,rect)) notify_size(rect,rollback);
        else [window setFrame:rollback display:NO];
    }
    NSSize current_accepted_size() const { return accepted_size; }
    // Offer a previously accepted content size to a freshly attached resizable
    // successor. Constrained sizes are applied; refusals retain the default.
    void restore_content_size(NSSize desired) {
        if(![NSThread isMainThread] || !window || !view || resizing) return;
        if(view->canResize()!=kResultOk) return;
        ViewRect target{};
        if(!content_rectangle(desired,target)) return;
        tresult constrained=kResultFalse;
        {
            ResizeGuard guard(resizing);
            constrained=view->checkSizeConstraint(&target);
        }
        NSSize resolved{};
        if(constrained==kResultOk) {
            if(!extent(target,resolved)) return;
        } else if(constrained==kNotImplemented) {
            if(!extent(target,resolved)) return;
        } else {
            return;
        }
        if(NSEqualSizes(resolved,accepted_size)) return;
        const auto rollback=[window frame];
        ResizeGuard guard(resizing);
        [window setContentSize:resolved];
        notify_size(target,rollback);
    }
private:
    struct ResizeGuard {
        bool& active;
        explicit ResizeGuard(bool& flag):active(flag) { active=true; }
        ~ResizeGuard() { active=false; }
        ResizeGuard(const ResizeGuard&)=delete;
        ResizeGuard& operator=(const ResizeGuard&)=delete;
    };
    static int16 text_control_key(unichar character) {
        switch(character) {
        case '\t': return KEY_TAB;
        case '\r': return KEY_RETURN;
        case 0x03: return KEY_ENTER;
        case 0x1b: return KEY_ESCAPE;
        case 0x7f: return KEY_BACK;
        default: return 0;
        }
    }
    static int16 nontext_key(unichar character) {
        switch(character) {
        case NSLeftArrowFunctionKey: return KEY_LEFT;
        case NSRightArrowFunctionKey: return KEY_RIGHT;
        case NSUpArrowFunctionKey: return KEY_UP;
        case NSDownArrowFunctionKey: return KEY_DOWN;
        case NSHomeFunctionKey: return KEY_HOME;
        case NSEndFunctionKey: return KEY_END;
        case NSPageUpFunctionKey: return KEY_PAGEUP;
        case NSPageDownFunctionKey: return KEY_PAGEDOWN;
        case NSInsertFunctionKey: return KEY_INSERT;
        case NSDeleteFunctionKey: return KEY_DELETE;
        default:
            if(character>=NSF1FunctionKey && character<=NSF12FunctionKey)
                return KEY_F1+(character-NSF1FunctionKey);
            if(character>=NSF13FunctionKey && character<=NSF24FunctionKey)
                return KEY_F13+(character-NSF13FunctionKey);
            return 0;
        }
    }
    static bool content_rectangle(NSSize size,ViewRect& rect) {
        if(!(size.width>=1 && size.width<=4096 && size.height>=1 && size.height<=4096))
            return false;
        rect=ViewRect(0,0,static_cast<int32>(size.width+0.5),static_cast<int32>(size.height+0.5));
        return true;
    }
    tresult notify_size(ViewRect& rect,NSRect rollback) {
        const auto result=view->onSize(&rect);
        if(result==kResultOk) accepted_size=[[window contentView] bounds].size;
        else [window setFrame:rollback display:NO];
        return result;
    }
};
} // namespace hex_instance

// AppKit's delegate is non-owning. EditorWindow detaches it before releasing
// the frame or view. The frame guards programmatic and nested resize callbacks.
@interface HexVSTEditorResizeDelegate : NSObject <NSWindowDelegate> {
    hex_instance::EditorFrame* editor_frame;
}
- (instancetype)initWithEditorFrame:(hex_instance::EditorFrame*)frame;
@end

@implementation HexVSTEditorResizeDelegate
- (instancetype)initWithEditorFrame:(hex_instance::EditorFrame*)frame {
    self=[super init];
    if(self) editor_frame=frame;
    return self;
}
- (NSSize)windowWillResize:(NSWindow*)sender toSize:(NSSize)size {
    return editor_frame->constrain_window_resize(size);
}
- (void)windowDidResize:(NSNotification*)notification {
    editor_frame->window_did_resize();
}
- (void)windowDidBecomeKey:(NSNotification*)notification {
    editor_frame->focus_changed(true);
}
- (void)windowDidResignKey:(NSNotification*)notification {
    editor_frame->focus_changed(false);
}
@end

// Observes key-window transitions through NSNotificationCenter so plug-ins
// replacing the window delegate cannot drop focus tracking.
@interface HexVSTEditorFocusObserver : NSObject {
    hex_instance::EditorFrame* editor_frame;
}
- (instancetype)initWithEditorFrame:(hex_instance::EditorFrame*)frame;
- (void)windowDidBecomeKey:(NSNotification*)notification;
- (void)windowDidResignKey:(NSNotification*)notification;
@end

@implementation HexVSTEditorFocusObserver
- (instancetype)initWithEditorFrame:(hex_instance::EditorFrame*)frame {
    self=[super init];
    if(self) editor_frame=frame;
    return self;
}
- (void)windowDidBecomeKey:(NSNotification*)notification {
    (void)notification;
    editor_frame->focus_changed(true);
}
- (void)windowDidResignKey:(NSNotification*)notification {
    (void)notification;
    editor_frame->focus_changed(false);
}
@end

// Subclass NSApplication for the isolated editor helper so plain Spacebar is
// reserved before plug-in nested event loops, sendEvent:, or local monitors,
// and nested menu tracking keeps the editor panel behind plug-in menus.
@interface HexVSTEditorApplication : NSApplication {
@public
    hex_instance::TransportSpaceHook transport_space_hook;
    NSPanel* editor_panel;
    std::function<void(NSEvent*)> prepare_editor_click;
}
@end

@implementation HexVSTEditorApplication
- (NSEvent*)nextEventMatchingMask:(NSEventMask)mask
                        untilDate:(NSDate*)expiration
                           inMode:(NSRunLoopMode)mode
                          dequeue:(BOOL)deqFlag {
    if(deqFlag && editor_panel) hex_instance::sync_editor_window_order(editor_panel);
    for(int skipped=0;skipped<64;++skipped) {
        NSEvent* event=[super nextEventMatchingMask:mask
                                          untilDate:expiration
                                             inMode:mode
                                            dequeue:deqFlag];
        if(!event || !deqFlag) return event;
        // A plug-in can dequeue the first click in its own tracking loop.
        // Establish focus before handing it the event, never on a peek.
        if(prepare_editor_click && hex_instance::is_mouse_down([event type]))
            prepare_editor_click(event);
        const auto hook=transport_space_hook;
        if(hook.intercept && hook.intercept(hook.context,event)) continue;
        return event;
    }
    return nil;
}
- (void)sendEvent:(NSEvent*)event {
    const auto hook=transport_space_hook;
    if(hook.intercept && hook.intercept(hook.context,event)) return;
    [super sendEvent:event];
    if(editor_panel) hex_instance::sync_editor_window_order(editor_panel);
}
@end

// Guards a non-activating open/reopen so a plug-in's attached() callback cannot
// steal macOS key focus or order the panel front before placement finishes, and
// prevents direct panel sendEvent:/performKeyEquivalent: from taking Spacebar.
@interface HexVSTEditorPanel : NSPanel {
@public
    BOOL suppress_activation;
    hex_instance::TransportSpaceHook transport_space_hook;
    hex_instance::UnusedKeyHook unused_key_hook;
}
@end

@implementation HexVSTEditorPanel
- (BOOL)canBecomeKeyWindow { return !suppress_activation && [super canBecomeKeyWindow]; }
- (BOOL)canBecomeMainWindow { return !suppress_activation && [super canBecomeMainWindow]; }
- (void)makeKeyWindow { if(!suppress_activation) [super makeKeyWindow]; }
- (void)makeKeyAndOrderFront:(id)sender {
    if(!suppress_activation) {
        [super makeKeyAndOrderFront:sender];
        hex_instance::sync_editor_window_order(self);
    }
}
- (void)orderFront:(id)sender {
    if(!suppress_activation) {
        [super orderFront:sender];
        hex_instance::sync_editor_window_order(self);
    }
}
- (void)sendEvent:(NSEvent*)event {
    const auto hook=transport_space_hook;
    if(hook.intercept && hook.intercept(hook.context,event)) return;
    if(!suppress_activation && event && hex_instance::is_mouse_down([event type]) && ![NSApp isActive])
        [NSApp activateIgnoringOtherApps:YES];
    [super sendEvent:event];
    if(!suppress_activation) hex_instance::sync_editor_window_order(self);
}
// The end of the responder chain. A key arrives here only after the plug-in's
// SDK view and the focused native view have both passed it on.
- (void)keyDown:(NSEvent*)event {
    const auto hook=unused_key_hook;
    if(hook.handle && hook.handle(hook.context,event)) return;
    [super keyDown:event];
}
- (BOOL)performKeyEquivalent:(NSEvent*)event {
    const auto hook=transport_space_hook;
    if(hook.intercept && hook.intercept(hook.context,event)) return YES;
    return [super performKeyEquivalent:event];
}
@end

namespace hex_instance {
// A file picker can suspend the worker's outer main loop. This source runs on
// the same lane inside AppKit's modal panel mode. Its handler must outlive it
// and leave SDK calls, including editor detach, to the outer main loop.
class ModalEditorRequest {
    CFRunLoopSourceRef source;
public:
    template<class Handle>
    explicit ModalEditorRequest(Handle& handle) {
        CFRunLoopSourceContext context{};
        context.info=&handle;
        context.perform=[](void* info) { (*static_cast<Handle*>(info))(); };
        source=CFRunLoopSourceCreate(kCFAllocatorDefault,0,&context);
        if(source)
            CFRunLoopAddSource(CFRunLoopGetMain(),source,(CFStringRef)NSModalPanelRunLoopMode);
    }
    ModalEditorRequest(const ModalEditorRequest&)=delete;
    ModalEditorRequest& operator=(const ModalEditorRequest&)=delete;
    ~ModalEditorRequest() {
        if(source) {
            CFRunLoopSourceInvalidate(source);
            CFRelease(source);
        }
    }
    explicit operator bool() const { return source!=nullptr; }
    void notify() const {
        CFRunLoopSourceSignal(source);
        CFRunLoopWakeUp(CFRunLoopGetMain());
    }
    static void cancel_file_picker(NSApplication* app) {
        // NSOpenPanel inherits NSSavePanel. Leave sheets and custom dialogs
        // with their owners. AppKit returns Cancel to the SDK's caller.
        if([[app modalWindow] isKindOfClass:[NSSavePanel class]])
            [app stopModalWithCode:NSModalResponseCancel];
    }
};

// AppKit's default deactivate rule follows only the helper. Treat Hex and
// its editor helpers as one foreground group without transferring the view.
class EditorPanelVisibility {
    bool hidden_for_application=false;
public:
    static void configure(NSPanel* panel) {
        [panel setFloatingPanel:YES];
        [panel setLevel:NSFloatingWindowLevel];
        [panel setHidesOnDeactivate:NO];
    }
    bool is_open(NSPanel* panel) const {
        return panel && (hidden_for_application || [panel isVisible]);
    }
    void sync(NSPanel* panel,bool hex_is_foreground) {
        if(!is_open(panel)) return; // A user close stays closed.
        if(hex_is_foreground && hidden_for_application) {
            hidden_for_application=false;
            [panel orderFrontRegardless]; // Keep focus in the Hex window.
        } else if(!hex_is_foreground && !hidden_for_application) {
            hidden_for_application=true;
            [panel orderOut:nil];
        }
    }
    void reset() { hidden_for_application=false; }
};

inline bool is_editor_foreground_group(pid_t foreground,pid_t editor,pid_t owner,NSString* bundle_identifier) {
    if(foreground<=0) return false;
    if(foreground==editor || foreground==owner) return true;
    // Each plug-in has its own helper. Keep sibling panels visible while
    // moving between them, scoped to the same directly supervising Hex PID.
    if(owner<=0 || ![bundle_identifier length] ||
        ![bundle_identifier isEqualToString:[[NSRunningApplication currentApplication] bundleIdentifier]]) return false;
    proc_bsdinfo info{};
    return proc_pidinfo(foreground,PROC_PIDTBSDINFO,0,&info,sizeof(info))==static_cast<int>(sizeof(info)) &&
        info.pbi_ppid==static_cast<uint32_t>(owner);
}

inline std::optional<EditorPosition> editor_window_position(
    NSWindow* window,std::optional<NSSize> accepted_content=std::nullopt) {
    if(!window) return std::nullopt;
    const auto frame=[window frame];
    const auto content=accepted_content?*accepted_content:[[window contentView] bounds].size;
    uint16_t width=0,height=0;
    if(content.width>=1 && content.width<=4096 && content.height>=1 && content.height<=4096) {
        width=static_cast<uint16_t>(content.width+0.5);
        height=static_cast<uint16_t>(content.height+0.5);
    }
    const EditorPosition position{NSMinX(frame),NSMaxY(frame),width,height};
    return position.valid()?std::optional<EditorPosition>(position):std::nullopt;
}

inline void restore_editor_window_position(NSWindow* window,EditorPosition position) {
    if(position.valid()) {
        const auto frame=[window frame];
        const auto content=[window contentRectForFrameRect:frame];
        const auto title_height=NSHeight(frame)-NSHeight(content);
        const auto title=NSMakeRect(position.x,position.y-title_height,NSWidth(frame),title_height);
        // Keep enough room to grab the title bar in logical screen points.
        const auto drag_width=std::min(NSWidth(title),title_height);
        for(NSScreen* screen in [NSScreen screens]) {
            const auto visible_title=NSIntersectionRect(title,[screen visibleFrame]);
            if(!NSIsEmptyRect(visible_title) && NSWidth(visible_title)>=drag_width &&
                NSHeight(visible_title)>=title_height) {
                [window setFrameTopLeftPoint:NSMakePoint(position.x,position.y)];
                return;
            }
        }
    }
    [window center]; // The old display can disappear during replacement.
}

inline bool owner_is_frontmost_application(pid_t owner) {
    if(owner<=0) return false;
    auto* active=[[NSWorkspace sharedWorkspace] frontmostApplication];
    return active && [active processIdentifier]==owner;
}

inline void restore_owner_application_focus(pid_t owner) {
    if(owner<=0) return;
    auto* app=[NSRunningApplication runningApplicationWithProcessIdentifier:owner];
    if(!app) return;
    if([NSApp respondsToSelector:@selector(yieldActivationToApplication:)])
        [NSApp performSelector:@selector(yieldActivationToApplication:) withObject:app];
    [app activateWithOptions:0];
}

} // namespace hex_instance
