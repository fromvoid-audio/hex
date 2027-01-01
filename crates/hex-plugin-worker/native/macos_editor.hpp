// Main-lane AppKit window for the original isolated instance's SDK view.
#pragma once
#include "macos_editor_frame.hpp"

namespace hex_instance {
// Owns the window and one SDK reference. Explicit teardown precedes controller
// release. On a refused detach the isolated process retains foreign resources.
class EditorWindow {
    HexVSTEditorPanel* prepared_panel=nil;
    HexVSTEditorPanel* window=nil;
    IPlugView* view=nullptr;
    EditorFrame* frame=nullptr;
    HexVSTEditorResizeDelegate* resize_delegate=nil;
    HexVSTEditorFocusObserver* focus_observer=nil;
    id space_monitor=nil;
    EditorPanelVisibility visibility;
    const pid_t owner;
    std::chrono::steady_clock::time_point next_application_check{};
    std::optional<std::chrono::steady_clock::time_point> nonactivating_focus_guard_until{};
    bool reserve_transport_space=false;
    void (*transport_press_callback)(void*)=nullptr;
    void* transport_press_context=nullptr;
    void (*solo_key_callback)(void*,EditorShortcut)=nullptr;
    void* solo_key_context=nullptr;
    bool attached=false,frame_set=false,quarantined=false,app_initialized=false;
public:
    explicit EditorWindow(pid_t owner):owner(owner) {}
    EditorWindow(const EditorWindow&)=delete;
    EditorWindow& operator=(const EditorWindow&)=delete;
    ~EditorWindow() {
        discard_prepared_panel();
        detach_application_panel();
        uninstall_transport_space_interception();
        if(window) window->unused_key_hook=UnusedKeyHook{};
        remove_focus_observer();
    }
    void configure_transport_space(bool reserve,void (*callback)(void*),void* context) {
        reserve_transport_space=reserve;
        transport_press_callback=callback;
        transport_press_context=context;
        if(window && frame) {
            if(reserve_transport_space) install_transport_space_interception();
            else uninstall_transport_space_interception();
        }
    }
    // Report the solo keys that the plug-in leaves unused. The plug-in sees them
    // first because a custom drawn text field cannot be told from other controls.
    void configure_solo_keys(void (*callback)(void*,EditorShortcut),void* context) {
        solo_key_callback=callback;
        solo_key_context=context;
    }
    // Only a fresh interactive insertion opts in. Keep this panel completely
    // separate from visibility, focus and SDK ownership until the open request.
    void prepare_panel() {
        if(prepared_panel || window || view || quarantined) return;
        initialize_application();
        prepared_panel=[[HexVSTEditorPanel alloc] initWithContentRect:NSMakeRect(0,0,640,480)
            styleMask:NSWindowStyleMaskTitled|NSWindowStyleMaskClosable
            backing:NSBackingStoreBuffered defer:NO];
        if(prepared_panel) {
            prepared_panel->suppress_activation=YES;
            [prepared_panel setReleasedWhenClosed:NO];
        }
    }
    void discard_prepared_panel() {
        [prepared_panel release];
        prepared_panel=nil;
    }
    void quarantine() { quarantined=true; }
    bool close() {
        nonactivating_focus_guard_until.reset();
        detach_application_panel();
        if(quarantined) return false;
        uninstall_transport_space_interception();
        if(window) window->unused_key_hook=UnusedKeyHook{};
        remove_focus_observer();
        if(!view) return true;
        const bool was_visible=window && [window isVisible];
        if(frame) frame->focus_changed(false);
        if(resize_delegate) {
            [window setDelegate:nil];
            [resize_delegate release];resize_delegate=nil;
        }
        if(window) [window orderOut:nil];
        if(frame) frame->invalidate();
        if(attached) {
            const auto removed_result=view->removed();
            if(removed_result!=kResultOk) {
                static const auto log=os_log_create("org.portalsurfer.hex.vst3","editor");
                os_log(log,"vst3 editor view->removed() returned %d; continuing teardown",static_cast<int>(removed_result));
            }
            attached=false;
        }
        if(frame_set) {
            const auto unset_result=view->setFrame(nullptr);
            if(unset_result!=kResultOk) {
                static const auto log=os_log_create("org.portalsurfer.hex.vst3","editor");
                os_log(log,"vst3 editor view->setFrame(nullptr) returned %d; continuing teardown",static_cast<int>(unset_result));
            }
            frame_set=false;
        }
        view->release();view=nullptr;
        if(frame) { frame->release_host_owner();frame=nullptr; }
        if(window) {
            if(was_visible) [window close];
            [window release];window=nil;
        }
        visibility.reset();
        return true;
    }
    bool is_open() const { return visibility.is_open(window); }
    std::optional<EditorPosition> position() const {
        return is_open()?editor_window_position(window,frame?std::optional<NSSize>(frame->current_accepted_size()):std::nullopt):std::nullopt;
    }
    std::optional<EditorState> open(IPlugView* editor,bool activate,
                                    std::optional<EditorPosition> placement=std::nullopt) {
        view=editor;
        if(!view) {
            discard_prepared_panel();
            return EditorState::Unavailable;
        }
        if(view->isPlatformTypeSupported(kPlatformTypeNSView)!=kResultOk) return unavailable();
        ViewRect rect{};
        const auto size_result=view->getSize(&rect);
        // Some views need an NSView before they can report a
        // size. Keep the temporary panel hidden until the view confirms it.
        const bool deferred_size=size_result==kNotInitialized;
        NSSize size=NSMakeSize(640,480);
        if(!deferred_size && (size_result!=kResultOk || !EditorFrame::extent(rect,size)))
            return unavailable();

        const bool restore_owner=!activate && owner_is_frontmost_application(owner);
        nonactivating_focus_guard_until.reset();
        initialize_application();
        const auto style=EditorFrame::window_style(*view);
        if(prepared_panel) {
            window=prepared_panel;
            prepared_panel=nil;
            if([window styleMask]!=style) [window setStyleMask:style];
            [window setContentSize:size];
        } else {
            window=[[HexVSTEditorPanel alloc] initWithContentRect:NSMakeRect(0,0,size.width,size.height)
                styleMask:style backing:NSBackingStoreBuffered defer:NO];
        }
        if(!window) return unavailable();
        window->suppress_activation=!activate;
        EditorPanelVisibility::configure(window);
        attach_application_panel();
        [window setReleasedWhenClosed:NO];
        [window setTitle:@"vst3 editor"];
        if(!placement && !deferred_size) [window center];
        frame=new(std::nothrow) EditorFrame(window,view);
        if(!frame) return unavailable();
        // Register transport-Space interception before view->attached() so our
        // application hook and local monitor precede any plug-in key monitors.
        if(reserve_transport_space) install_transport_space_interception();
        if(solo_key_callback) window->unused_key_hook={&EditorWindow::handle_unused_key,this};
        const auto frame_result=view->setFrame(frame);
        frame_set=frame_result==kResultOk;
        if(!frame_set && frame_result!=kNotImplemented) return unavailable();
        if(view->attached([window contentView],kPlatformTypeNSView)!=kResultOk) return unavailable();
        attached=true;
        if(deferred_size) {
            ViewRect actual{};
            if(view->getSize(&actual)!=kResultOk || frame->resizeView(view,&actual)!=kResultOk)
                return unavailable();
            if(!placement) [window center];
        }
        resize_delegate=[[HexVSTEditorResizeDelegate alloc] initWithEditorFrame:frame];
        if(!resize_delegate) return unavailable();
        [window setDelegate:resize_delegate];
        focus_observer=[[HexVSTEditorFocusObserver alloc] initWithEditorFrame:frame];
        if(!focus_observer) return unavailable();
        [[NSNotificationCenter defaultCenter] addObserver:focus_observer
                                                 selector:@selector(windowDidBecomeKey:)
                                                     name:NSWindowDidBecomeKeyNotification
                                                   object:window];
        [[NSNotificationCenter defaultCenter] addObserver:focus_observer
                                                 selector:@selector(windowDidResignKey:)
                                                     name:NSWindowDidResignKeyNotification
                                                   object:window];
        // Offer prior accepted dimensions before restoring top-left so reachability
        // checks use the successor's final accepted frame width and height.
        if(placement && placement->has_size())
            frame->restore_content_size(NSMakeSize(placement->width,placement->height));
        // Apply the original top-left after attachment, when the SDK view
        // has supplied its final size. Ordering the panel keeps Hex focused.
        if(placement) restore_editor_window_position(window,*placement);
        if(activate) {
            [window makeKeyAndOrderFront:nil];
            [NSApp activateIgnoringOtherApps:YES];
            if([window isKeyWindow]) frame->focus_changed(true);
        } else {
            [window orderFrontRegardless];
            window->suppress_activation=NO;
            if([window isKeyWindow]) [window resignKeyWindow];
            if(restore_owner) {
                if([NSApp isActive]) restore_owner_application_focus(owner);
                nonactivating_focus_guard_until=std::chrono::steady_clock::now()+std::chrono::milliseconds(400);
            }
        }
        next_application_check=std::chrono::steady_clock::now()+std::chrono::milliseconds(100);
        if(!is_open()) return unavailable();
        frame->begin_transport_input();
        return EditorState::Open;
    }
    template<class TransportPress>
    bool pump(bool reserve_space,TransportPress send_transport_press) {
        if(!window) return true;
        @autoreleasepool {
            sync_editor_window_order(window);
            // Bound AppKit event work before the next control/cancellation check.
            int pumped=0;
            for(int n=0;n<32 && is_open();++n) {
                NSEvent* event=[NSApp nextEventMatchingMask:NSEventMaskAny untilDate:[NSDate distantPast]
                    inMode:NSDefaultRunLoopMode dequeue:YES];
                if(!event) break;
                ++pumped;
                const auto type=[event type];
                // Some plug-ins create a plain NSApplication before the host.
                if(is_mouse_down(type) && ![NSApp isKindOfClass:[HexVSTEditorApplication class]])
                    prepare_mouse_down(event);
                bool transport_press=false;
                const bool reserved_space=reserve_space && frame &&
                    frame->try_reserve_transport_space(event,&transport_press,false);
                if(!reserved_space &&
                   (!frame || !frame->handle_key_event(event,reserve_space?&transport_press:nullptr)))
                    [NSApp sendEvent:event];
                sync_editor_window_order(window);
                if(transport_press) send_transport_press();
            }
            if(pumped>0) {
                [NSApp updateWindows];
                sync_editor_window_order(window);
            }
            if(nonactivating_focus_guard_until && is_open() && owner>0) {
                if(std::chrono::steady_clock::now()>=*nonactivating_focus_guard_until ||
                   [NSEvent pressedMouseButtons]!=0 ||
                   has_visible_plugin_popup(window)) {
                    nonactivating_focus_guard_until.reset();
                } else if([NSApp isActive] || [window isKeyWindow]) {
                    if([window isKeyWindow]) [window resignKeyWindow];
                    restore_owner_application_focus(owner);
                    nonactivating_focus_guard_until.reset();
                }
            }
            if(is_open() && owner>0) {
                const auto now=std::chrono::steady_clock::now();
                if(now>=next_application_check) {
                    next_application_check=now+std::chrono::milliseconds(100);
                    auto* active=[[NSWorkspace sharedWorkspace] frontmostApplication];
                    if(active && [active processIdentifier]>0) {
                        visibility.sync(window,is_editor_foreground_group(
                            [active processIdentifier],::getpid(),owner,[active bundleIdentifier]));
                        sync_editor_window_order(window);
                    }
                }
            }
        }
        return is_open() || close();
    }
private:
    void initialize_application() {
        if(app_initialized) return;
        [HexVSTEditorApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        [NSApp finishLaunching];
        app_initialized=true;
    }
    void attach_application_panel() {
        if(window && [NSApp isKindOfClass:[HexVSTEditorApplication class]]) {
            auto* app=static_cast<HexVSTEditorApplication*>(NSApp);
            app->editor_panel=window;
            app->prepare_editor_click=[this](NSEvent* event) { prepare_mouse_down(event); };
        }
    }
    void detach_application_panel() {
        if(window && [NSApp isKindOfClass:[HexVSTEditorApplication class]]) {
            auto* app=static_cast<HexVSTEditorApplication*>(NSApp);
            if(app->editor_panel==window) {
                app->prepare_editor_click=nullptr;
                app->editor_panel=nil;
            }
        }
    }
    void prepare_mouse_down(NSEvent* event) {
        if(!attached || ![window isVisible]) return;
        nonactivating_focus_guard_until.reset();
        NSWindow* target=[event window];
        if(target) activate_for_mouse_down();
        // Auto-open leaves the panel non-key. Never steal focus from a menu or dialog.
        if(target==window && ![window isKeyWindow] &&
           ![NSApp modalWindow] && ![window attachedSheet])
            [window makeKeyWindow];
    }
    // A floating NSPanel in an Accessory helper can receive mouse-down while
    // [NSApp isActive] is still NO (e.g. after non-activating open or clicking
    // from Hex). Activate the helper and drain AppKit activation events before
    // dispatching mouse-down so plug-in popups (JUCE PopupMenu / NSMenu) see an
    // active foreground process and are not dismissed by delayed activation.
    void activate_for_mouse_down() {
        if([NSApp isActive]) return;
        [NSApp activateIgnoringOtherApps:YES];
        if(owner<=0) {
            for(int n=0;n<8 && ![NSApp isActive];++n) {
                NSEvent* appkit=[NSApp nextEventMatchingMask:NSEventMaskAppKitDefined
                                                   untilDate:[NSDate distantPast]
                                                      inMode:NSDefaultRunLoopMode
                                                     dequeue:YES];
                if(!appkit) break;
                [NSApp sendEvent:appkit];
            }
            return;
        }
        const auto deadline=std::chrono::steady_clock::now()+std::chrono::milliseconds(40);
        while(![NSApp isActive] && std::chrono::steady_clock::now()<deadline) {
            NSEvent* appkit=[NSApp nextEventMatchingMask:NSEventMaskAppKitDefined
                                               untilDate:[NSDate dateWithTimeIntervalSinceNow:0.004]
                                                  inMode:NSDefaultRunLoopMode
                                                 dequeue:YES];
            if(appkit) [NSApp sendEvent:appkit];
        }
    }
    static bool intercept_transport_space(void* context,NSEvent* event) {
        auto* self=static_cast<EditorWindow*>(context);
        if(!self || !self->reserve_transport_space || !self->frame || !self->is_open())
            return false;
        bool press=false;
        if(!self->frame->try_reserve_transport_space(event,&press,false)) return false;
        if(press && self->transport_press_callback)
            self->transport_press_callback(self->transport_press_context);
        return true;
    }
    static bool handle_unused_key(void* context,NSEvent* event) {
        auto* self=static_cast<EditorWindow*>(context);
        const auto shortcut=solo_shortcut(event);
        if(shortcut==EditorShortcut::None || !self->frame || !self->is_open()) return false;
        if(![event isARepeat] && self->frame->pressed_since_open(event))
            self->solo_key_callback(self->solo_key_context,shortcut);
        return true;
    }
    void install_transport_space_interception() {
        const TransportSpaceHook hook{&EditorWindow::intercept_transport_space,this};
        if(window) window->transport_space_hook=hook;
        if(NSApp && [NSApp isKindOfClass:[HexVSTEditorApplication class]])
            static_cast<HexVSTEditorApplication*>(NSApp)->transport_space_hook=hook;
        if(!space_monitor) {
            EditorWindow* self=this;
            space_monitor=[NSEvent addLocalMonitorForEventsMatchingMask:(NSEventMaskKeyDown|NSEventMaskKeyUp)
                handler:^NSEvent*(NSEvent* event) {
                    return EditorWindow::intercept_transport_space(self,event)?nil:event;
                }];
        }
    }
    void uninstall_transport_space_interception() {
        if(space_monitor) {
            [NSEvent removeMonitor:space_monitor];
            space_monitor=nil;
        }
        if(window) window->transport_space_hook=TransportSpaceHook{};
        if(NSApp && [NSApp isKindOfClass:[HexVSTEditorApplication class]]) {
            auto* app=static_cast<HexVSTEditorApplication*>(NSApp);
            if(app->transport_space_hook.context==this)
                app->transport_space_hook=TransportSpaceHook{};
        }
    }
    void remove_focus_observer() {
        if(focus_observer) {
            [[NSNotificationCenter defaultCenter] removeObserver:focus_observer];
            [focus_observer release];
            focus_observer=nil;
        }
    }
    std::optional<EditorState> unavailable() {
        if(!close()) return std::nullopt;
        return EditorState::Unavailable;
    }
};
} // namespace hex_instance
