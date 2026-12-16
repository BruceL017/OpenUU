import SwiftUI
import UIKit

struct MobileRemoteCanvasView: UIViewRepresentable {
    let renderer: IOSVideoDisplayRenderer
    let aspectRatio: CGFloat
    let touchMode: TouchControlMode
    let videoFitMode: VideoFitMode
    let isImmersive: Bool
    let cursorPos: CGPoint
    let cursorKind: String
    let activePopovers: [WindowTopologyItem]
    let popoverReadyIDs: Set<UInt32>
    let parentLogicalSize: CGSize
    let popoverRenderers: [UInt32: IOSVideoDisplayRenderer]
    let resetToken: Int
    let zoomCommandScale: CGFloat
    let zoomCommandToken: Int

    let onZoomChanged: (CGFloat) -> Void
    let onCursorPosChanged: (CGPoint) -> Void
    let onMouseEvent: (_ nx: CGFloat, _ ny: CGFloat, _ type: UInt8, _ button: UInt32, _ clickCount: UInt32) -> Void
    let onPopoverMouseEvent: (_ windowID: UInt32, _ lx: Float, _ ly: Float, _ effRelX: Float, _ effRelY: Float, _ type: UInt8, _ button: UInt32, _ clickCount: UInt32) -> Void
    let onScrollEvent: (_ nx: CGFloat, _ ny: CGFloat, _ dx: Float, _ dy: Float, _ scrollPhase: UInt32, _ momentumPhase: UInt32) -> Void
    let onPopoverScrollEvent: (_ windowID: UInt32, _ lx: Float, _ ly: Float, _ dx: Float, _ dy: Float, _ scrollPhase: UInt32, _ momentumPhase: UInt32) -> Void
    let onGestureBadgeChanged: (String?) -> Void
    let onToggleKeyboard: () -> Void
    let onToggleToolbar: () -> Void

    func makeUIView(context: Context) -> RemoteCanvasContainerView {
        let view = RemoteCanvasContainerView(renderer: renderer)
        applyCallbacks(to: view)
        view.updateConfiguration(
            aspectRatio: aspectRatio,
            touchMode: touchMode,
            videoFitMode: videoFitMode,
            isImmersive: isImmersive,
            cursorPos: cursorPos,
            cursorKind: cursorKind,
            activePopovers: activePopovers,
            popoverReadyIDs: popoverReadyIDs,
            parentLogicalSize: parentLogicalSize,
            popoverRenderers: popoverRenderers,
            resetToken: resetToken,
            zoomCommandScale: zoomCommandScale,
            zoomCommandToken: zoomCommandToken
        )
        return view
    }

    func updateUIView(_ uiView: RemoteCanvasContainerView, context: Context) {
        applyCallbacks(to: uiView)
        uiView.updateConfiguration(
            aspectRatio: aspectRatio,
            touchMode: touchMode,
            videoFitMode: videoFitMode,
            isImmersive: isImmersive,
            cursorPos: cursorPos,
            cursorKind: cursorKind,
            activePopovers: activePopovers,
            popoverReadyIDs: popoverReadyIDs,
            parentLogicalSize: parentLogicalSize,
            popoverRenderers: popoverRenderers,
            resetToken: resetToken,
            zoomCommandScale: zoomCommandScale,
            zoomCommandToken: zoomCommandToken
        )
    }

    func sizeThatFits(
        _ proposal: ProposedViewSize,
        uiView: RemoteCanvasContainerView,
        context: Context
    ) -> CGSize? {
        if let w = proposal.width, let h = proposal.height, w.isFinite, h.isFinite {
            return CGSize(width: w, height: h)
        }
        let width = (proposal.width?.isFinite == true) ? proposal.width! : uiView.bounds.width
        let height = (proposal.height?.isFinite == true) ? proposal.height! : uiView.bounds.height
        return CGSize(width: width, height: height)
    }

    private func applyCallbacks(to view: RemoteCanvasContainerView) {
        view.onZoomChanged = onZoomChanged
        view.onCursorPosChanged = onCursorPosChanged
        view.onMouseEvent = onMouseEvent
        view.onPopoverMouseEvent = onPopoverMouseEvent
        view.onScrollEvent = onScrollEvent
        view.onPopoverScrollEvent = onPopoverScrollEvent
        view.onGestureBadgeChanged = onGestureBadgeChanged
        view.onToggleKeyboard = onToggleKeyboard
        view.onToggleToolbar = onToggleToolbar
    }
}

/// Passive hardware touch observer that immediately brakes active scroll momentum on finger-down.
private final class MomentumBrakeTouchObserver: UIGestureRecognizer {
    var onTouchDown: (() -> Void)?

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent) {
        super.touchesBegan(touches, with: event)
        onTouchDown?()
        state = .failed
    }
}

@MainActor
private final class DisplayLinkProxy: NSObject {
    weak var owner: RemoteCanvasContainerView?
    init(owner: RemoteCanvasContainerView) {
        self.owner = owner
    }
    @objc func tick(_ link: CADisplayLink) {
        owner?.handleMomentumTick(link)
    }
}

/// Recognizes "Hold 1st finger stationary + Tap 2nd finger" as a secondary (Right) click.
private final class HoldTapSecondaryClickRecognizer: UIGestureRecognizer {
    private var primaryTouch: UITouch?
    private var primaryStartPoint: CGPoint = .zero
    private var primaryBeganAt: CFAbsoluteTime = 0
    private var secondaryTouch: UITouch?
    private var secondaryStartPoint: CGPoint = .zero
    private var secondaryBeganAt: CFAbsoluteTime = 0

    private(set) var primaryLocationInView: CGPoint = .zero

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent) {
        super.touchesBegan(touches, with: event)
        let now = CFAbsoluteTimeGetCurrent()

        if primaryTouch == nil {
            guard touches.count == 1, let first = touches.first else {
                state = .failed
                return
            }
            primaryTouch = first
            primaryStartPoint = first.location(in: view)
            primaryBeganAt = now
            return
        }

        if secondaryTouch == nil {
            guard touches.count == 1, let second = touches.first, now - primaryBeganAt >= 0.05 else {
                state = .failed
                return
            }
            secondaryTouch = second
            secondaryStartPoint = second.location(in: view)
            secondaryBeganAt = now
            return
        }

        state = .failed
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent) {
        super.touchesMoved(touches, with: event)
        if let prim = primaryTouch, touches.contains(prim) {
            let p = prim.location(in: view)
            if hypot(p.x - primaryStartPoint.x, p.y - primaryStartPoint.y) > 20 {
                state = .failed
                return
            }
        }
        if let sec = secondaryTouch, touches.contains(sec) {
            let p = sec.location(in: view)
            if hypot(p.x - secondaryStartPoint.x, p.y - secondaryStartPoint.y) > 20 {
                state = .failed
                return
            }
        }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent) {
        super.touchesEnded(touches, with: event)
        let now = CFAbsoluteTimeGetCurrent()

        if let sec = secondaryTouch, touches.contains(sec) {
            if let prim = primaryTouch, !touches.contains(prim), now - secondaryBeganAt <= 0.32 {
                primaryLocationInView = prim.location(in: view)
                state = .recognized
            } else {
                state = .failed
            }
            return
        }

        if let prim = primaryTouch, touches.contains(prim) {
            state = .failed
        }
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent) {
        super.touchesCancelled(touches, with: event)
        state = .failed
    }

    override func reset() {
        super.reset()
        primaryTouch = nil
        secondaryTouch = nil
        primaryStartPoint = .zero
        secondaryStartPoint = .zero
        primaryBeganAt = 0
        secondaryBeganAt = 0
    }
}

/// Screen-space vector cursor overlay rendered above `videoHostView` so it never scales up or shifts
/// hotspot when the remote canvas is zoomed (`1.0x ... 5.0x`). The vector tip/center is anchored at
/// `Self.hotspot`, matching `videoHostView.convert(localPt, to: container)` 1:1.
private final class MacCursorOverlayView: UIView {
    static let boxSize = CGSize(width: 36, height: 36)
    static let hotspot = CGPoint(x: 10, y: 10)

    var cursorKind: String = "arrow" {
        didSet {
            if oldValue != cursorKind {
                setNeedsDisplay()
            }
        }
    }

    override init(frame: CGRect) {
        super.init(frame: CGRect(origin: .zero, size: Self.boxSize))
        isOpaque = false
        backgroundColor = .clear
        isUserInteractionEnabled = false
        contentMode = .redraw
        layer.shadowColor = UIColor.black.cgColor
        layer.shadowOpacity = 0.55
        layer.shadowRadius = 2.0
        layer.shadowOffset = CGSize(width: 0, height: 1)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func placeHotspot(at pointInSuperview: CGPoint) {
        frame = CGRect(
            x: pointInSuperview.x - Self.hotspot.x,
            y: pointInSuperview.y - Self.hotspot.y,
            width: Self.boxSize.width,
            height: Self.boxSize.height
        )
    }

    override func draw(_ rect: CGRect) {
        guard let ctx = UIGraphicsGetCurrentContext() else { return }
        let hx = Self.hotspot.x
        let hy = Self.hotspot.y

        switch cursorKind.lowercased() {
        case "ibeam", "text":
            let h: CGFloat = 18.0
            let s: CGFloat = 3.8
            let drawIBeam = { (color: UIColor, width: CGFloat) in
                ctx.saveGState()
                ctx.setStrokeColor(color.cgColor)
                ctx.setLineWidth(width)
                ctx.setLineCap(.round)
                ctx.move(to: CGPoint(x: hx, y: hy - h * 0.5))
                ctx.addLine(to: CGPoint(x: hx, y: hy + h * 0.5))
                ctx.move(to: CGPoint(x: hx - s, y: hy - h * 0.5))
                ctx.addLine(to: CGPoint(x: hx + s, y: hy - h * 0.5))
                ctx.move(to: CGPoint(x: hx - s, y: hy + h * 0.5))
                ctx.addLine(to: CGPoint(x: hx + s, y: hy + h * 0.5))
                ctx.strokePath()
                ctx.restoreGState()
            }
            drawIBeam(.white, 3.4)
            drawIBeam(.black, 1.6)

        case "pointing_hand", "hand", "pointer":
            // Precision pointer with exact hotspot at `(hx, hy)` + link indicator dot
            let s: CGFloat = 17.5
            let path = UIBezierPath()
            path.move(to: CGPoint(x: hx, y: hy))
            path.addLine(to: CGPoint(x: hx, y: hy + s))
            path.addLine(to: CGPoint(x: hx + s * 0.32, y: hy + s * 0.72))
            path.addLine(to: CGPoint(x: hx + s * 0.56, y: hy + s * 1.08))
            path.addLine(to: CGPoint(x: hx + s * 0.74, y: hy + s * 0.96))
            path.addLine(to: CGPoint(x: hx + s * 0.50, y: hy + s * 0.62))
            path.addLine(to: CGPoint(x: hx + s * 0.85, y: hy + s * 0.58))
            path.close()
            path.lineJoinStyle = .round
            UIColor.black.setFill()
            path.fill()
            UIColor.white.setStroke()
            path.lineWidth = 1.6
            path.stroke()

            let dotRect = CGRect(x: hx - 2.6, y: hy - 2.6, width: 5.2, height: 5.2)
            let dot = UIBezierPath(ovalIn: dotRect)
            UIColor(red: 48.0 / 255.0, green: 209.0 / 255.0, blue: 88.0 / 255.0, alpha: 1.0).setFill()
            dot.fill()
            UIColor.white.setStroke()
            dot.lineWidth = 1.0
            dot.stroke()

        default:
            // Classic macOS arrow pointer whose tip is strictly at `(hx, hy)`
            let s: CGFloat = 18.0
            let path = UIBezierPath()
            path.move(to: CGPoint(x: hx, y: hy))
            path.addLine(to: CGPoint(x: hx, y: hy + s))
            path.addLine(to: CGPoint(x: hx + s * 0.32, y: hy + s * 0.72))
            path.addLine(to: CGPoint(x: hx + s * 0.56, y: hy + s * 1.08))
            path.addLine(to: CGPoint(x: hx + s * 0.74, y: hy + s * 0.96))
            path.addLine(to: CGPoint(x: hx + s * 0.50, y: hy + s * 0.62))
            path.addLine(to: CGPoint(x: hx + s * 0.85, y: hy + s * 0.58))
            path.close()
            path.lineJoinStyle = .round
            UIColor.black.setFill()
            path.fill()
            UIColor.white.setStroke()
            path.lineWidth = 1.6
            path.stroke()
        }
    }
}

final class RemoteCanvasContainerView: UIView, UIGestureRecognizerDelegate {
    private struct PlacedPopoverEntry {
        let item: WindowTopologyItem
        let frameInHost: CGRect
        let effRelX: Float
        let effRelY: Float
    }

    private let renderer: IOSVideoDisplayRenderer
    private let videoHostView = UIView()
    private let mainVideoClipView = UIView()
    private let cursorOverlayView = MacCursorOverlayView()

    private var aspectRatio: CGFloat = 16.0 / 10.0
    private var touchMode: TouchControlMode = .snugTouch
    private var videoFitMode: VideoFitMode = .fit
    private var isImmersive: Bool = false
    private var cursorPos: CGPoint = CGPoint(x: 0.5, y: 0.5)
    private var cursorKind: String = "arrow"
    private var lastResetToken: Int = -1
    private var lastZoomCommandToken: Int = -1

    // Floating kind==2 popover video overlays
    private var activePopovers: [WindowTopologyItem] = []
    private var popoverReadyIDs: Set<UInt32> = []
    private var parentLogicalSize: CGSize = CGSize(width: 960, height: 600)
    private var popoverRenderers: [UInt32: IOSVideoDisplayRenderer] = [:]
    private var popoverViews: [UInt32: UIView] = [:]
    private var placedPopovers: [PlacedPopoverEntry] = []

    private var zoomScale: CGFloat = 1.0
    private var panOffset: CGPoint = .zero
    private var pinchStartScale: CGFloat = 1.0
    private var pinchLastCentroid: CGPoint = .zero
    private var isActivelyPinching: Bool = false

    private var lastSingleTapEndedAt: CFAbsoluteTime = 0
    private var lastSingleTapPoint: CGPoint = .zero
    private var isDraggingRemoteMouse: Bool = false
    private var isDoubleTapHoldDragging: Bool = false

    private var longPressStartLocation: CGPoint = .zero
    private var longPressLastLocation: CGPoint = .zero
    private var isLongPressDragging: Bool = false
    private var suppressLongPressRightClick: Bool = false

    // Snug single-finger phased scroll & 60/120Hz inertial momentum state
    private struct ScrollVelocitySample {
        let time: CFAbsoluteTime
        let dx: Float
        let dy: Float
    }
    private var isSnugOneFingerScrolling: Bool = false
    private var snugScrollAnchorNormalized: CGPoint = CGPoint(x: 0.5, y: 0.5)
    private var scrollVelocitySamples: [ScrollVelocitySample] = []
    private var momentumDisplayLink: CADisplayLink?
    private var momentumVelocity: CGPoint = .zero // remote logical pt / sec
    private var momentumLastTimestamp: CFTimeInterval = 0
    private var momentumFirstTick: Bool = false
    private var touchBrakedMomentum: Bool = false

    private var momentumBrakeObserver: MomentumBrakeTouchObserver!
    private var longPressRecognizer: UILongPressGestureRecognizer!
    private var pinchRecognizer: UIPinchGestureRecognizer!
    private var twoFingerPanRecognizer: UIPanGestureRecognizer!
    private var holdTapSecondaryRecognizer: HoldTapSecondaryClickRecognizer!
    private var pointerHoverRecognizer: UIHoverGestureRecognizer!
    private var pointerScrollRecognizer: UIPanGestureRecognizer!
    private var badgeClearWorkItem: DispatchWorkItem?

    // Hardware pointer (Bluetooth mouse / Magic Keyboard trackpad) state
    private var isHardwarePointerActive: Bool = false
    private var lastHoverDispatchTime: CFAbsoluteTime = 0
    private var activePointerTouch: UITouch?
    private var activePointerButton: UInt32 = 0
    private var activePointerClickCount: UInt32 = 1
    private var lastPointerDownTime: CFAbsoluteTime = 0
    private var lastPointerDownPoint: CGPoint = .zero
    private var lastPointerDownButton: UInt32 = 0

    var onZoomChanged: ((CGFloat) -> Void)?
    var onCursorPosChanged: ((CGPoint) -> Void)?
    var onMouseEvent: ((_ nx: CGFloat, _ ny: CGFloat, _ type: UInt8, _ button: UInt32, _ clickCount: UInt32) -> Void)?
    var onPopoverMouseEvent: ((_ windowID: UInt32, _ lx: Float, _ ly: Float, _ effRelX: Float, _ effRelY: Float, _ type: UInt8, _ button: UInt32, _ clickCount: UInt32) -> Void)?
    var onScrollEvent: ((_ nx: CGFloat, _ ny: CGFloat, _ dx: Float, _ dy: Float, _ scrollPhase: UInt32, _ momentumPhase: UInt32) -> Void)?
    var onPopoverScrollEvent: ((_ windowID: UInt32, _ lx: Float, _ ly: Float, _ dx: Float, _ dy: Float, _ scrollPhase: UInt32, _ momentumPhase: UInt32) -> Void)?
    var onGestureBadgeChanged: ((String?) -> Void)?
    var onToggleKeyboard: (() -> Void)?
    var onToggleToolbar: (() -> Void)?

    private static let minZoom: CGFloat = 1.0
    private static let maxZoom: CGFloat = 5.0
    private static let trackpadSensitivity: CGFloat = 1.35
    private static let obsidianBg = UIColor(red: 9.0 / 255.0, green: 9.0 / 255.0, blue: 11.0 / 255.0, alpha: 1.0)
    private static let popoverBorderColor = UIColor(red: 63.0 / 255.0, green: 63.0 / 255.0, blue: 70.0 / 255.0, alpha: 1.0)

    init(renderer: IOSVideoDisplayRenderer) {
        self.renderer = renderer
        super.init(frame: .zero)
        backgroundColor = Self.obsidianBg
        clipsToBounds = true
        isMultipleTouchEnabled = true

        // Keep videoHostView unclipped so right-click menus extending past window edges into letterbox bars remain visible!
        videoHostView.backgroundColor = .clear
        videoHostView.clipsToBounds = false
        addSubview(videoHostView)

        mainVideoClipView.backgroundColor = .black
        mainVideoClipView.clipsToBounds = true
        mainVideoClipView.layer.cornerRadius = 4
        mainVideoClipView.isUserInteractionEnabled = false
        videoHostView.addSubview(mainVideoClipView)

        attachDisplayLayerIfNeeded()
        addSubview(cursorOverlayView)

        setupGestures()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var bounds: CGRect {
        didSet {
            if oldValue.size != bounds.size {
                setNeedsLayout()
                layoutIfNeeded()
            }
        }
    }

    override func willMove(toWindow newWindow: UIWindow?) {
        super.willMove(toWindow: newWindow)
        if newWindow == nil {
            stopMomentum(emitEndEvent: false)
        }
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil {
            attachDisplayLayerIfNeeded()
            setNeedsLayout()
            layoutIfNeeded()
        }
    }

    private func attachDisplayLayerIfNeeded() {
        renderer.configureOnMainActor(videoFitMode: videoFitMode)
        if renderer.displayLayer.superlayer !== mainVideoClipView.layer {
            renderer.displayLayer.removeFromSuperlayer()
            mainVideoClipView.layer.insertSublayer(renderer.displayLayer, at: 0)
        }
        if mainVideoClipView.bounds.width > 1 && mainVideoClipView.bounds.height > 1 {
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            renderer.displayLayer.frame = mainVideoClipView.bounds
            CATransaction.commit()
        }
    }

    private func setupGestures() {
        let brakeObserver = MomentumBrakeTouchObserver(target: nil, action: nil)
        brakeObserver.cancelsTouchesInView = false
        brakeObserver.delaysTouchesBegan = false
        brakeObserver.delaysTouchesEnded = false
        brakeObserver.delegate = self
        brakeObserver.onTouchDown = { [weak self] in
            self?.handleTouchDownForMomentumBrake()
        }
        momentumBrakeObserver = brakeObserver

        let singleTap = UITapGestureRecognizer(target: self, action: #selector(handleSingleTap(_:)))
        singleTap.numberOfTapsRequired = 1
        singleTap.numberOfTouchesRequired = 1
        singleTap.delegate = self

        let twoFingerTap = UITapGestureRecognizer(target: self, action: #selector(handleTwoFingerTap(_:)))
        twoFingerTap.numberOfTapsRequired = 1
        twoFingerTap.numberOfTouchesRequired = 2
        twoFingerTap.delegate = self

        let holdTapSecondary = HoldTapSecondaryClickRecognizer(
            target: self,
            action: #selector(handleHoldTapSecondaryClick(_:))
        )
        holdTapSecondary.cancelsTouchesInView = false
        holdTapSecondary.delegate = self
        holdTapSecondaryRecognizer = holdTapSecondary

        let longPress = UILongPressGestureRecognizer(target: self, action: #selector(handleLongPress(_:)))
        longPress.minimumPressDuration = 0.30
        longPress.allowableMovement = 14
        longPress.numberOfTouchesRequired = 1
        longPress.delegate = self
        longPressRecognizer = longPress

        let oneFingerPan = UIPanGestureRecognizer(target: self, action: #selector(handleOneFingerPan(_:)))
        oneFingerPan.minimumNumberOfTouches = 1
        oneFingerPan.maximumNumberOfTouches = 1
        oneFingerPan.delegate = self

        let twoFingerPan = UIPanGestureRecognizer(target: self, action: #selector(handleTwoFingerPan(_:)))
        twoFingerPan.minimumNumberOfTouches = 2
        twoFingerPan.maximumNumberOfTouches = 2
        twoFingerPan.delegate = self
        twoFingerPanRecognizer = twoFingerPan

        let pinch = UIPinchGestureRecognizer(target: self, action: #selector(handlePinch(_:)))
        pinch.delegate = self
        pinchRecognizer = pinch

        let threeFingerTap = UITapGestureRecognizer(target: self, action: #selector(handleThreeFingerTap(_:)))
        threeFingerTap.numberOfTapsRequired = 1
        threeFingerTap.numberOfTouchesRequired = 3
        threeFingerTap.delegate = self

        let threeFingerSwipeUp = UISwipeGestureRecognizer(target: self, action: #selector(handleThreeFingerSwipe(_:)))
        threeFingerSwipeUp.numberOfTouchesRequired = 3
        threeFingerSwipeUp.direction = .up
        threeFingerSwipeUp.delegate = self

        let threeFingerSwipeDown = UISwipeGestureRecognizer(target: self, action: #selector(handleThreeFingerSwipe(_:)))
        threeFingerSwipeDown.numberOfTouchesRequired = 3
        threeFingerSwipeDown.direction = .down
        threeFingerSwipeDown.delegate = self

        let directTouchOnly = [NSNumber(value: UITouch.TouchType.direct.rawValue)]
        [
            brakeObserver,
            singleTap, twoFingerTap, holdTapSecondary, longPress,
            oneFingerPan, twoFingerPan,
            threeFingerTap, threeFingerSwipeUp, threeFingerSwipeDown
        ].forEach { $0.allowedTouchTypes = directTouchOnly }

        let hover = UIHoverGestureRecognizer(target: self, action: #selector(handlePointerHover(_:)))
        hover.delegate = self
        pointerHoverRecognizer = hover

        let pointerScroll = UIPanGestureRecognizer(target: self, action: #selector(handlePointerScroll(_:)))
        pointerScroll.allowedTouchTypes = []
        pointerScroll.allowedScrollTypesMask = .all
        pointerScroll.delegate = self
        pointerScrollRecognizer = pointerScroll

        [
            brakeObserver,
            singleTap, twoFingerTap, holdTapSecondary, longPress,
            oneFingerPan, twoFingerPan, pinch,
            threeFingerTap, threeFingerSwipeUp, threeFingerSwipeDown,
            hover, pointerScroll
        ].forEach { addGestureRecognizer($0) }
    }

    func updateConfiguration(
        aspectRatio: CGFloat,
        touchMode: TouchControlMode,
        videoFitMode: VideoFitMode,
        isImmersive: Bool,
        cursorPos: CGPoint,
        cursorKind: String,
        activePopovers: [WindowTopologyItem],
        popoverReadyIDs: Set<UInt32>,
        parentLogicalSize: CGSize,
        popoverRenderers: [UInt32: IOSVideoDisplayRenderer],
        resetToken: Int,
        zoomCommandScale: CGFloat,
        zoomCommandToken: Int
    ) {
        let validAspect = aspectRatio.isFinite && aspectRatio > 0.1 ? aspectRatio : (16.0 / 10.0)
        let aspectChanged = abs(self.aspectRatio - validAspect) > 0.005
        let fitModeChanged = (self.videoFitMode != videoFitMode)
        let immersiveChanged = (self.isImmersive != isImmersive)

        let modeChanged = (self.touchMode != touchMode)
        self.aspectRatio = validAspect
        self.touchMode = touchMode
        if modeChanged && touchMode != .snugTouch {
            stopMomentum(emitEndEvent: true)
            touchBrakedMomentum = false
        }
        self.videoFitMode = videoFitMode
        self.isImmersive = isImmersive
        self.cursorPos = cursorPos
        self.activePopovers = activePopovers
        self.popoverReadyIDs = popoverReadyIDs
        self.parentLogicalSize = parentLogicalSize
        self.popoverRenderers = popoverRenderers

        if window != nil && renderer.displayLayer.superlayer !== mainVideoClipView.layer {
            attachDisplayLayerIfNeeded()
            setNeedsLayout()
        }

        if fitModeChanged {
            renderer.setVideoFitMode(videoFitMode)
        }

        if immersiveChanged {
            backgroundColor = isImmersive ? .black : Self.obsidianBg
            mainVideoClipView.layer.cornerRadius = isImmersive ? 0 : 4
        }

        if self.cursorKind != cursorKind {
            self.cursorKind = cursorKind
            cursorOverlayView.cursorKind = cursorKind
        }

        if resetToken != lastResetToken {
            lastResetToken = resetToken
            if zoomScale != 1.0 || panOffset != .zero {
                zoomScale = 1.0
                panOffset = .zero
                applyVideoTransform()
            }
        } else if zoomCommandToken != lastZoomCommandToken {
            lastZoomCommandToken = zoomCommandToken
            let clamped = min(max(zoomCommandScale, Self.minZoom), Self.maxZoom)
            if abs(zoomScale - clamped) > 0.005 {
                zoomScale = clamped
                if zoomScale <= 1.01 {
                    zoomScale = 1.0
                    panOffset = .zero
                } else {
                    clampPanOffset()
                }
                UIView.animate(withDuration: 0.16) {
                    self.applyVideoTransform()
                }
            }
        }

        cursorOverlayView.isHidden = (touchMode != .trackpad) || isHardwarePointerActive
        if aspectChanged || fitModeChanged || immersiveChanged {
            setNeedsLayout()
        } else {
            syncPopovers()
            layoutCursorOverlay()
        }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let fitted = (videoFitMode == .fill)
            ? aspectFillRect(aspect: aspectRatio, in: bounds)
            : aspectFitRect(aspect: aspectRatio, in: bounds)
        videoHostView.transform = .identity
        videoHostView.frame = fitted
        mainVideoClipView.frame = videoHostView.bounds
        if renderer.displayLayer.superlayer === mainVideoClipView.layer {
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            renderer.displayLayer.frame = mainVideoClipView.bounds
            CATransaction.commit()
        }
        syncPopovers()
        clampPanOffset()
        applyVideoTransform()
        layoutCursorOverlay()
    }

    private func syncPopovers() {
        let activeIDs = Set(activePopovers.map(\.window_id))
        for (winID, view) in popoverViews where !activeIDs.contains(winID) {
            view.removeFromSuperview()
            popoverViews.removeValue(forKey: winID)
        }
        placedPopovers.removeAll(keepingCapacity: true)

        let hostW = videoHostView.bounds.width
        let hostH = videoHostView.bounds.height
        let containerW = max(bounds.width, hostW)
        let containerH = max(bounds.height, hostH)
        let offsetX = (containerW - hostW) * 0.5
        let offsetY = (containerH - hostH) * 0.5
        let parentW = max(parentLogicalSize.width, 1)
        let parentH = max(parentLogicalSize.height, 1)

        for pop in activePopovers {
            guard pop.width > 1, pop.height > 1, let popRenderer = popoverRenderers[pop.window_id] else { continue }
            let popView: UIView
            if let existing = popoverViews[pop.window_id] {
                popView = existing
            } else {
                let v = UIView()
                v.isUserInteractionEnabled = false
                v.backgroundColor = .clear
                v.layer.cornerRadius = 6
                v.layer.borderWidth = 0.75
                v.layer.borderColor = Self.popoverBorderColor.cgColor
                v.layer.shadowColor = UIColor.black.cgColor
                v.layer.shadowOpacity = 0.48
                v.layer.shadowRadius = 8
                v.layer.shadowOffset = CGSize(width: 0, height: 4)
                v.layer.masksToBounds = false
                videoHostView.addSubview(v)
                popoverViews[pop.window_id] = v
                popView = v
            }

            if popRenderer.displayLayer.superlayer !== popView.layer {
                popRenderer.configureOnMainActor(videoFitMode: .fit, isPopover: true)
                popRenderer.displayLayer.removeFromSuperlayer()
                popRenderer.displayLayer.cornerRadius = 6
                popRenderer.displayLayer.masksToBounds = true
                popView.layer.addSublayer(popRenderer.displayLayer)
            }

            popView.isHidden = !popoverReadyIDs.contains(pop.window_id)

            guard hostW > 1, hostH > 1 else { continue }
            let popWPx = min(max((CGFloat(pop.width) / parentW) * hostW, 1), containerW)
            let popHPx = min(max((CGFloat(pop.height) / parentH) * hostH, 1), containerH)
            let rawLeftPx = (CGFloat(pop.rel_x) / parentW) * hostW
            let rawTopPx = (CGFloat(pop.rel_y) / parentH) * hostH
            let clampedLeftPx = min(max(rawLeftPx, -offsetX), max(-offsetX, hostW + offsetX - popWPx))
            let clampedTopPx = min(max(rawTopPx, -offsetY), max(-offsetY, hostH + offsetY - popHPx))

            let frameInHost = CGRect(x: clampedLeftPx, y: clampedTopPx, width: popWPx, height: popHPx)
            popView.frame = frameInHost
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            popRenderer.displayLayer.frame = popView.bounds
            CATransaction.commit()

            placedPopovers.append(
                PlacedPopoverEntry(
                    item: pop,
                    frameInHost: frameInHost,
                    effRelX: Float((clampedLeftPx / hostW) * parentW),
                    effRelY: Float((clampedTopPx / hostH) * parentH)
                )
            )
        }

        // Always keep screen-space virtual cursor floating above `videoHostView` and all popovers
        bringSubviewToFront(cursorOverlayView)
    }

    private func aspectFitRect(aspect: CGFloat, in container: CGRect) -> CGRect {
        guard container.width > 1, container.height > 1 else { return container }
        let containerAspect = container.width / container.height
        let targetW: CGFloat = containerAspect > aspect ? container.height * aspect : container.width
        let targetH: CGFloat = containerAspect > aspect ? container.height : container.width / aspect
        return CGRect(
            x: (container.width - targetW) * 0.5,
            y: (container.height - targetH) * 0.5,
            width: targetW,
            height: targetH
        )
    }

    private func aspectFillRect(aspect: CGFloat, in container: CGRect) -> CGRect {
        guard container.width > 1, container.height > 1 else { return container }
        let containerAspect = container.width / container.height
        let targetW: CGFloat = containerAspect > aspect ? container.width : container.height * aspect
        let targetH: CGFloat = containerAspect > aspect ? container.width / aspect : container.height
        return CGRect(
            x: (container.width - targetW) * 0.5,
            y: (container.height - targetH) * 0.5,
            width: targetW,
            height: targetH
        )
    }

    private func clampPanOffset() {
        let scaledW = videoHostView.bounds.width * zoomScale
        let scaledH = videoHostView.bounds.height * zoomScale
        if zoomScale <= 1.01 && videoFitMode == .fit {
            panOffset = .zero
            return
        }
        let extraMargin: CGFloat = zoomScale > 1.01 ? 48 : 0
        let maxX = max(0, (scaledW - bounds.width) * 0.5 + extraMargin)
        let maxY = max(0, (scaledH - bounds.height) * 0.5 + extraMargin)
        panOffset.x = min(max(panOffset.x, -maxX), maxX)
        panOffset.y = min(max(panOffset.y, -maxY), maxY)
    }

    private func applyVideoTransform() {
        videoHostView.transform = CGAffineTransform(translationX: panOffset.x, y: panOffset.y)
            .scaledBy(x: zoomScale, y: zoomScale)
        layoutCursorOverlay()
    }

    private func layoutCursorOverlay() {
        let w = videoHostView.bounds.width
        let h = videoHostView.bounds.height
        guard w > 1, h > 1 else { return }
        let localPt = CGPoint(
            x: min(max(cursorPos.x, 0), 1) * w,
            y: min(max(cursorPos.y, 0), 1) * h
        )
        let screenPt = videoHostView.convert(localPt, to: self)
        cursorOverlayView.placeHotspot(at: screenPt)
    }

    private var activePointerPopover: PlacedPopoverEntry?

    private func normalizedPoint(from gesture: UIGestureRecognizer) -> CGPoint {
        normalizedPoint(atSelfPoint: gesture.location(in: self))
    }

    private func normalizedPoint(atSelfPoint ptInSelf: CGPoint) -> CGPoint {
        let pt = convert(ptInSelf, to: videoHostView)
        let w = max(videoHostView.bounds.width, 1)
        let h = max(videoHostView.bounds.height, 1)
        if !placedPopovers.isEmpty {
            return CGPoint(x: pt.x / w, y: pt.y / h)
        }
        return CGPoint(x: min(max(pt.x / w, 0), 1), y: min(max(pt.y / h, 0), 1))
    }

    private func dispatchMouse(
        nx: CGFloat,
        ny: CGFloat,
        type: UInt8,
        button: UInt32,
        clickCount: UInt32
    ) {
        let hostW = max(videoHostView.bounds.width, 1)
        let hostH = max(videoHostView.bounds.height, 1)
        let pt = CGPoint(x: nx * hostW, y: ny * hostH)

        let targetEntry: PlacedPopoverEntry?
        if type == 1 {
            targetEntry = placedPopovers.reversed().first { $0.frameInHost.contains(pt) }
            activePointerPopover = targetEntry
        } else if (type == 2 || type == 3), let locked = activePointerPopover,
                  placedPopovers.contains(where: { $0.item.window_id == locked.item.window_id }) {
            targetEntry = placedPopovers.first { $0.item.window_id == locked.item.window_id }
            if type == 2 { activePointerPopover = nil }
        } else {
            if type == 2 { activePointerPopover = nil }
            targetEntry = placedPopovers.reversed().first { $0.frameInHost.contains(pt) }
        }

        if let entry = targetEntry {
            let fw = max(entry.frameInHost.width, 1)
            let fh = max(entry.frameInHost.height, 1)
            let lx = min(max(Float((pt.x - entry.frameInHost.minX) / fw), 0), 1) * entry.item.width
            let ly = min(max(Float((pt.y - entry.frameInHost.minY) / fh), 0), 1) * entry.item.height
            onPopoverMouseEvent?(
                entry.item.window_id,
                lx,
                ly,
                entry.effRelX,
                entry.effRelY,
                type,
                button,
                clickCount
            )
            return
        }

        let clampedX = min(max(nx, 0), 1)
        let clampedY = min(max(ny, 0), 1)
        onMouseEvent?(clampedX, clampedY, type, button, clickCount)
    }

    private func dispatchScroll(
        nx: CGFloat,
        ny: CGFloat,
        dx: Float,
        dy: Float,
        scrollPhase: UInt32 = 0,
        momentumPhase: UInt32 = 0
    ) {
        let hostW = max(videoHostView.bounds.width, 1)
        let hostH = max(videoHostView.bounds.height, 1)
        let pt = CGPoint(x: nx * hostW, y: ny * hostH)
        if let entry = placedPopovers.reversed().first(where: { $0.frameInHost.contains(pt) }) {
            let fw = max(entry.frameInHost.width, 1)
            let fh = max(entry.frameInHost.height, 1)
            let lx = min(max(Float((pt.x - entry.frameInHost.minX) / fw), 0), 1) * entry.item.width
            let ly = min(max(Float((pt.y - entry.frameInHost.minY) / fh), 0), 1) * entry.item.height
            onPopoverScrollEvent?(entry.item.window_id, lx, ly, dx, dy, scrollPhase, momentumPhase)
            return
        }
        onScrollEvent?(min(max(nx, 0), 1), min(max(ny, 0), 1), dx, dy, scrollPhase, momentumPhase)
    }

    // MARK: - Snug Single-Finger Scroll & Inertia Engine

    private var isCoastingMomentum: Bool {
        momentumDisplayLink != nil
    }

    private func remoteScrollDelta(fromCanvasDelta delta: CGPoint) -> (dx: Float, dy: Float) {
        let hostW = max(videoHostView.bounds.width * zoomScale, 1)
        let hostH = max(videoHostView.bounds.height * zoomScale, 1)
        let remoteW = max(parentLogicalSize.width, 320)
        let remoteH = max(parentLogicalSize.height, 240)
        let scaleX = Float(remoteW / hostW)
        let scaleY = Float(remoteH / hostH)
        return (Float(delta.x) * scaleX, Float(delta.y) * scaleY)
    }

    private func handleTouchDownForMomentumBrake() {
        guard touchMode == .snugTouch, isCoastingMomentum else { return }
        stopMomentum(emitEndEvent: true)
        touchBrakedMomentum = true
    }

    private func stopMomentum(emitEndEvent: Bool) {
        guard let link = momentumDisplayLink else { return }
        link.invalidate()
        momentumDisplayLink = nil
        momentumVelocity = .zero
        momentumLastTimestamp = 0
        if emitEndEvent {
            dispatchScroll(
                nx: snugScrollAnchorNormalized.x,
                ny: snugScrollAnchorNormalized.y,
                dx: 0,
                dy: 0,
                scrollPhase: 0,
                momentumPhase: 3
            )
        }
    }

    private func recordScrollSample(dx: Float, dy: Float) {
        let now = CFAbsoluteTimeGetCurrent()
        scrollVelocitySamples.append(ScrollVelocitySample(time: now, dx: dx, dy: dy))
        let cutoff = now - 0.12
        if scrollVelocitySamples.count > 4 {
            scrollVelocitySamples.removeAll { $0.time < cutoff }
        }
    }

    private func startMomentumIfNeeded() {
        let now = CFAbsoluteTimeGetCurrent()
        guard let lastSample = scrollVelocitySamples.last,
              now - lastSample.time <= 0.068 else {
            scrollVelocitySamples.removeAll(keepingCapacity: true)
            return
        }

        let recent = scrollVelocitySamples.filter { now - $0.time <= 0.105 }
        scrollVelocitySamples.removeAll(keepingCapacity: true)
        guard let first = recent.first else { return }

        let span = max(now - first.time, 0.016)
        var sumX: Double = 0
        var sumY: Double = 0
        for s in recent {
            sumX += Double(s.dx)
            sumY += Double(s.dy)
        }
        var vx = sumX / span
        var vy = sumY / span

        // Axis lock when swipe is strongly vertical or horizontal to prevent diagonal drift
        if abs(vy) > abs(vx) * 2.6 {
            vx = 0
        } else if abs(vx) > abs(vy) * 2.6 {
            vy = 0
        }

        let speed = hypot(vx, vy)
        guard speed >= 175.0 else { return }
        let maxSpeed = 4200.0
        if speed > maxSpeed {
            let ratio = maxSpeed / speed
            vx *= ratio
            vy *= ratio
        }

        stopMomentum(emitEndEvent: false)
        momentumVelocity = CGPoint(x: vx, y: vy)
        momentumLastTimestamp = 0
        momentumFirstTick = true

        let proxy = DisplayLinkProxy(owner: self)
        let link = CADisplayLink(target: proxy, selector: #selector(DisplayLinkProxy.tick(_:)))
        link.add(to: .main, forMode: .common)
        momentumDisplayLink = link
    }

    fileprivate func handleMomentumTick(_ link: CADisplayLink) {
        guard touchMode == .snugTouch else {
            stopMomentum(emitEndEvent: true)
            return
        }
        let ts = link.timestamp
        let dt: Double
        if momentumLastTimestamp <= 0 {
            dt = 1.0 / 60.0
        } else {
            dt = min(max(ts - momentumLastTimestamp, 1.0 / 240.0), 0.05)
        }
        momentumLastTimestamp = ts

        let decay = pow(0.95, dt * 60.0)
        momentumVelocity.x *= decay
        momentumVelocity.y *= decay

        let speed = hypot(momentumVelocity.x, momentumVelocity.y)
        if speed < 26.0 {
            stopMomentum(emitEndEvent: true)
            return
        }

        let stepDx = Float(momentumVelocity.x * dt)
        let stepDy = Float(momentumVelocity.y * dt)
        let phase: UInt32 = momentumFirstTick ? 1 : 2
        momentumFirstTick = false
        dispatchScroll(
            nx: snugScrollAnchorNormalized.x,
            ny: snugScrollAnchorNormalized.y,
            dx: stepDx,
            dy: stepDy,
            scrollPhase: 0,
            momentumPhase: phase
        )
    }

    private func moveTrackpadCursor(by delta: CGPoint) {
        let w = max(videoHostView.bounds.width, 1)
        let h = max(videoHostView.bounds.height, 1)
        let sens = Self.trackpadSensitivity / max(zoomScale, 1.0)
        cursorPos = CGPoint(
            x: min(max(cursorPos.x + (delta.x * sens) / w, 0), 1),
            y: min(max(cursorPos.y + (delta.y * sens) / h, 0), 1)
        )
        layoutCursorOverlay()
        autoPanViewportForCursorIfNeeded()
        onCursorPosChanged?(cursorPos)
    }

    private func autoPanViewportForCursorIfNeeded() {
        guard zoomScale > 1.03 else { return }
        let w = videoHostView.bounds.width
        let h = videoHostView.bounds.height
        guard w > 1, h > 1, bounds.width > 1, bounds.height > 1 else { return }

        let ptInSelf = videoHostView.convert(CGPoint(x: cursorPos.x * w, y: cursorPos.y * h), to: self)
        let margin = min(max(min(bounds.width, bounds.height) * 0.14, 32), 64)

        var dx: CGFloat = 0
        var dy: CGFloat = 0
        if ptInSelf.x < margin { dx = (margin - ptInSelf.x) * 0.7 }
        else if ptInSelf.x > bounds.width - margin { dx = -(ptInSelf.x - (bounds.width - margin)) * 0.7 }
        if ptInSelf.y < margin { dy = (margin - ptInSelf.y) * 0.7 }
        else if ptInSelf.y > bounds.height - margin { dy = -(ptInSelf.y - (bounds.height - margin)) * 0.7 }

        if abs(dx) > 0.2 || abs(dy) > 0.2 {
            panOffset.x += dx
            panOffset.y += dy
            clampPanOffset()
            applyVideoTransform()
        }
    }

    private func showBadge(_ text: String?, autoClearAfter seconds: TimeInterval? = nil) {
        badgeClearWorkItem?.cancel()
        badgeClearWorkItem = nil
        onGestureBadgeChanged?(text)
        if let seconds, text != nil {
            let item = DispatchWorkItem { [weak self] in
                self?.onGestureBadgeChanged?(nil)
            }
            badgeClearWorkItem = item
            DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: item)
        }
    }

    private func emitRightClick(at target: CGPoint, haptic: Bool = true) {
        if haptic {
            UIImpactFeedbackGenerator(style: .medium).impactOccurred()
        }
        dispatchMouse(nx: target.x, ny: target.y, type: 0, button: 1, clickCount: 0)
        dispatchMouse(nx: target.x, ny: target.y, type: 1, button: 1, clickCount: 1)
        dispatchMouse(nx: target.x, ny: target.y, type: 2, button: 1, clickCount: 1)
        showBadge(L10n.t("badge.right_click"), autoClearAfter: 0.55)
    }

    // MARK: - Gesture Handlers

    @objc private func handleSingleTap(_ gesture: UITapGestureRecognizer) {
        guard gesture.state == .ended else { return }
        if touchBrakedMomentum {
            touchBrakedMomentum = false
            return
        }
        let now = CFAbsoluteTimeGetCurrent()
        let screenPt = gesture.location(in: self)
        let isDoubleClick = (now - lastSingleTapEndedAt < 0.34
            && hypot(screenPt.x - lastSingleTapPoint.x, screenPt.y - lastSingleTapPoint.y) < 38)
        let clickCount: UInt32 = isDoubleClick ? 2 : 1
        lastSingleTapEndedAt = now
        lastSingleTapPoint = screenPt

        let target: CGPoint = (touchMode == .trackpad) ? cursorPos : normalizedPoint(from: gesture)
        dispatchMouse(nx: target.x, ny: target.y, type: 0, button: 0, clickCount: 0)
        dispatchMouse(nx: target.x, ny: target.y, type: 1, button: 0, clickCount: clickCount)
        dispatchMouse(nx: target.x, ny: target.y, type: 2, button: 0, clickCount: clickCount)
    }

    @objc private func handleTwoFingerTap(_ gesture: UITapGestureRecognizer) {
        guard gesture.state == .ended else { return }
        let target: CGPoint = (touchMode == .trackpad) ? cursorPos : normalizedPoint(from: gesture)
        emitRightClick(at: target, haptic: true)
    }

    @objc private func handleHoldTapSecondaryClick(_ gesture: HoldTapSecondaryClickRecognizer) {
        guard gesture.state == .recognized else { return }
        suppressLongPressRightClick = true
        if longPressRecognizer.state == .began || longPressRecognizer.state == .changed {
            longPressRecognizer.isEnabled = false
            longPressRecognizer.isEnabled = true
        }
        let target: CGPoint = (touchMode == .trackpad)
            ? cursorPos
            : normalizedPoint(atSelfPoint: gesture.primaryLocationInView)
        emitRightClick(at: target, haptic: true)
    }

    @objc private func handleLongPress(_ gesture: UILongPressGestureRecognizer) {
        switch gesture.state {
        case .began:
            stopMomentum(emitEndEvent: true)
            touchBrakedMomentum = false
            suppressLongPressRightClick = false
            isLongPressDragging = false
            longPressStartLocation = gesture.location(in: self)
            longPressLastLocation = longPressStartLocation
            UIImpactFeedbackGenerator(style: .medium).impactOccurred()
            showBadge(L10n.t("badge.drag_or_right"))

        case .changed:
            guard !suppressLongPressRightClick else { return }
            let currentLoc = gesture.location(in: self)
            if !isLongPressDragging {
                guard hypot(currentLoc.x - longPressStartLocation.x, currentLoc.y - longPressStartLocation.y) > 6.0 else { return }
                isLongPressDragging = true
                showBadge(L10n.t("badge.left_dragging"))
                let startTarget: CGPoint = (touchMode == .trackpad) ? cursorPos : normalizedPoint(atSelfPoint: longPressStartLocation)
                dispatchMouse(nx: startTarget.x, ny: startTarget.y, type: 0, button: 0, clickCount: 0)
                dispatchMouse(nx: startTarget.x, ny: startTarget.y, type: 1, button: 0, clickCount: 1)
                let delta = CGPoint(x: currentLoc.x - longPressStartLocation.x, y: currentLoc.y - longPressStartLocation.y)
                longPressLastLocation = currentLoc
                emitDragMove(currentLoc: currentLoc, delta: delta)
            } else {
                let delta = CGPoint(x: currentLoc.x - longPressLastLocation.x, y: currentLoc.y - longPressLastLocation.y)
                longPressLastLocation = currentLoc
                emitDragMove(currentLoc: currentLoc, delta: delta)
            }

        case .ended, .cancelled, .failed:
            if isLongPressDragging {
                isLongPressDragging = false
                let target: CGPoint = (touchMode == .trackpad) ? cursorPos : normalizedPoint(from: gesture)
                dispatchMouse(nx: target.x, ny: target.y, type: 2, button: 0, clickCount: 1)
                showBadge(nil)
            } else if gesture.state == .ended && !suppressLongPressRightClick {
                let target: CGPoint = (touchMode == .trackpad) ? cursorPos : normalizedPoint(from: gesture)
                emitRightClick(at: target, haptic: false)
            } else {
                showBadge(nil)
            }
            suppressLongPressRightClick = false

        default:
            break
        }
    }

    private func emitDragMove(currentLoc: CGPoint, delta: CGPoint) {
        if touchMode == .trackpad {
            moveTrackpadCursor(by: delta)
            dispatchMouse(nx: cursorPos.x, ny: cursorPos.y, type: 3, button: 0, clickCount: 1)
        } else {
            let pt = normalizedPoint(atSelfPoint: currentLoc)
            dispatchMouse(nx: pt.x, ny: pt.y, type: 3, button: 0, clickCount: 1)
        }
    }

    @objc private func handleOneFingerPan(_ gesture: UIPanGestureRecognizer) {
        switch gesture.state {
        case .began:
            let wasBrakingMomentum = touchBrakedMomentum
            touchBrakedMomentum = false
            stopMomentum(emitEndEvent: false)

            let now = CFAbsoluteTimeGetCurrent()
            let startPt = gesture.location(in: self)
            if !wasBrakingMomentum
                && now - lastSingleTapEndedAt < 0.30
                && hypot(startPt.x - lastSingleTapPoint.x, startPt.y - lastSingleTapPoint.y) < 44 {
                isDoubleTapHoldDragging = true
                isSnugOneFingerScrolling = false
                lastSingleTapEndedAt = 0
                UIImpactFeedbackGenerator(style: .light).impactOccurred()
                showBadge(L10n.t("badge.dbl_dragging"))
                let target: CGPoint = (touchMode == .trackpad) ? cursorPos : normalizedPoint(from: gesture)
                dispatchMouse(nx: target.x, ny: target.y, type: 0, button: 0, clickCount: 0)
                dispatchMouse(nx: target.x, ny: target.y, type: 1, button: 0, clickCount: 1)
                gesture.setTranslation(.zero, in: self)
                return
            }

            isDoubleTapHoldDragging = false
            switch touchMode {
            case .snugTouch:
                isDraggingRemoteMouse = false
                isSnugOneFingerScrolling = true
                scrollVelocitySamples.removeAll(keepingCapacity: true)
                let pt = normalizedPoint(from: gesture)
                snugScrollAnchorNormalized = pt
                let delta = gesture.translation(in: self)
                gesture.setTranslation(.zero, in: self)
                let mapped = remoteScrollDelta(fromCanvasDelta: delta)
                recordScrollSample(dx: mapped.dx, dy: mapped.dy)
                // Position remote pointer over scroll target once before beginning phased pixel scroll
                dispatchMouse(nx: pt.x, ny: pt.y, type: 0, button: 0, clickCount: 0)
                dispatchScroll(nx: pt.x, ny: pt.y, dx: mapped.dx, dy: mapped.dy, scrollPhase: 1, momentumPhase: 0)

            case .directTouch:
                isSnugOneFingerScrolling = false
                if zoomScale > 1.03 {
                    isDraggingRemoteMouse = false
                } else {
                    let pt = normalizedPoint(from: gesture)
                    isDraggingRemoteMouse = true
                    dispatchMouse(nx: pt.x, ny: pt.y, type: 0, button: 0, clickCount: 0)
                    dispatchMouse(nx: pt.x, ny: pt.y, type: 1, button: 0, clickCount: 1)
                }

            case .trackpad:
                isSnugOneFingerScrolling = false
                let delta = gesture.translation(in: self)
                gesture.setTranslation(.zero, in: self)
                moveTrackpadCursor(by: delta)
                dispatchMouse(nx: cursorPos.x, ny: cursorPos.y, type: 0, button: 0, clickCount: 0)
            }

        case .changed:
            if isDoubleTapHoldDragging {
                if touchMode == .trackpad {
                    let delta = gesture.translation(in: self)
                    gesture.setTranslation(.zero, in: self)
                    moveTrackpadCursor(by: delta)
                    dispatchMouse(nx: cursorPos.x, ny: cursorPos.y, type: 3, button: 0, clickCount: 1)
                } else {
                    let pt = normalizedPoint(from: gesture)
                    dispatchMouse(nx: pt.x, ny: pt.y, type: 3, button: 0, clickCount: 1)
                }
                return
            }

            switch touchMode {
            case .snugTouch:
                guard isSnugOneFingerScrolling else { return }
                let delta = gesture.translation(in: self)
                gesture.setTranslation(.zero, in: self)
                let mapped = remoteScrollDelta(fromCanvasDelta: delta)
                recordScrollSample(dx: mapped.dx, dy: mapped.dy)
                dispatchScroll(
                    nx: snugScrollAnchorNormalized.x,
                    ny: snugScrollAnchorNormalized.y,
                    dx: mapped.dx,
                    dy: mapped.dy,
                    scrollPhase: 2,
                    momentumPhase: 0
                )

            case .directTouch:
                if zoomScale > 1.03 && !isDraggingRemoteMouse {
                    let delta = gesture.translation(in: self)
                    gesture.setTranslation(.zero, in: self)
                    panOffset.x += delta.x
                    panOffset.y += delta.y
                    clampPanOffset()
                    applyVideoTransform()
                } else if isDraggingRemoteMouse {
                    let pt = normalizedPoint(from: gesture)
                    dispatchMouse(nx: pt.x, ny: pt.y, type: 3, button: 0, clickCount: 1)
                }

            case .trackpad:
                let delta = gesture.translation(in: self)
                gesture.setTranslation(.zero, in: self)
                moveTrackpadCursor(by: delta)
                dispatchMouse(nx: cursorPos.x, ny: cursorPos.y, type: 0, button: 0, clickCount: 0)
            }

        case .ended, .cancelled, .failed:
            if isDoubleTapHoldDragging {
                isDoubleTapHoldDragging = false
                let target: CGPoint = (touchMode == .trackpad) ? cursorPos : normalizedPoint(from: gesture)
                dispatchMouse(nx: target.x, ny: target.y, type: 2, button: 0, clickCount: 1)
                showBadge(nil)
            } else if isSnugOneFingerScrolling {
                isSnugOneFingerScrolling = false
                dispatchScroll(
                    nx: snugScrollAnchorNormalized.x,
                    ny: snugScrollAnchorNormalized.y,
                    dx: 0,
                    dy: 0,
                    scrollPhase: 4,
                    momentumPhase: 0
                )
                if gesture.state == .ended {
                    startMomentumIfNeeded()
                } else {
                    scrollVelocitySamples.removeAll(keepingCapacity: true)
                }
            } else if isDraggingRemoteMouse {
                isDraggingRemoteMouse = false
                let pt = normalizedPoint(from: gesture)
                dispatchMouse(nx: pt.x, ny: pt.y, type: 2, button: 0, clickCount: 1)
            }

        default:
            break
        }
    }

    @objc private func handleTwoFingerPan(_ gesture: UIPanGestureRecognizer) {
        let pinchDelta = abs(pinchRecognizer.scale - 1.0)
        if isActivelyPinching || (pinchRecognizer.state == .changed && pinchDelta > 0.06) {
            gesture.setTranslation(.zero, in: self)
            return
        }

        // In Touch Fit mode when zoomed in (> 1.03x), 2-finger pan pans the viewport while 1-finger scrolls!
        if touchMode == .snugTouch && zoomScale > 1.03 {
            if gesture.state == .began || gesture.state == .changed {
                stopMomentum(emitEndEvent: true)
                let delta = gesture.translation(in: self)
                gesture.setTranslation(.zero, in: self)
                panOffset.x += delta.x
                panOffset.y += delta.y
                clampPanOffset()
                applyVideoTransform()
            }
            return
        }

        let target: CGPoint = (touchMode == .trackpad) ? cursorPos : normalizedPoint(from: gesture)
        let scale: Float = 1.6
        switch gesture.state {
        case .began:
            stopMomentum(emitEndEvent: false)
            let delta = gesture.translation(in: self)
            gesture.setTranslation(.zero, in: self)
            dispatchScroll(nx: target.x, ny: target.y, dx: Float(delta.x) * scale, dy: Float(delta.y) * scale, scrollPhase: 1, momentumPhase: 0)
        case .changed:
            let delta = gesture.translation(in: self)
            gesture.setTranslation(.zero, in: self)
            dispatchScroll(nx: target.x, ny: target.y, dx: Float(delta.x) * scale, dy: Float(delta.y) * scale, scrollPhase: 2, momentumPhase: 0)
        case .ended, .cancelled, .failed:
            dispatchScroll(nx: target.x, ny: target.y, dx: 0, dy: 0, scrollPhase: 4, momentumPhase: 0)
        default:
            break
        }
    }

    @objc private func handlePinch(_ gesture: UIPinchGestureRecognizer) {
        switch gesture.state {
        case .began:
            pinchStartScale = zoomScale
            pinchLastCentroid = gesture.location(in: self)
            isActivelyPinching = false
        case .changed:
            let centroid = gesture.location(in: self)
            if !isActivelyPinching {
                if abs(gesture.scale - 1.0) > 0.05 {
                    isActivelyPinching = true
                    pinchStartScale = zoomScale / max(gesture.scale, 0.01)
                    pinchLastCentroid = centroid
                } else {
                    return
                }
            }
            let oldZoom = max(zoomScale, 0.001)
            let nextZoom = min(max(pinchStartScale * gesture.scale, Self.minZoom), Self.maxZoom)
            let ratio = nextZoom / oldZoom
            let hostCenter = videoHostView.center
            let rel = CGPoint(x: pinchLastCentroid.x - hostCenter.x, y: pinchLastCentroid.y - hostCenter.y)
            let panDelta = CGPoint(x: centroid.x - pinchLastCentroid.x, y: centroid.y - pinchLastCentroid.y)
            zoomScale = nextZoom
            panOffset = CGPoint(
                x: (panOffset.x - rel.x) * ratio + rel.x + panDelta.x,
                y: (panOffset.y - rel.y) * ratio + rel.y + panDelta.y
            )
            pinchLastCentroid = centroid
            clampPanOffset()
            applyVideoTransform()
            onZoomChanged?(zoomScale)
        case .ended, .cancelled, .failed:
            isActivelyPinching = false
            if zoomScale < 1.04 {
                zoomScale = 1.0
                panOffset = .zero
                UIView.animate(withDuration: 0.18) { self.applyVideoTransform() }
                onZoomChanged?(1.0)
            }
        default:
            break
        }
    }

    @objc private func handleThreeFingerTap(_ gesture: UITapGestureRecognizer) {
        guard gesture.state == .ended else { return }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        onToggleKeyboard?()
    }

    @objc private func handleThreeFingerSwipe(_ gesture: UISwipeGestureRecognizer) {
        guard gesture.state == .ended else { return }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        onToggleToolbar?()
    }

    // MARK: - Hardware Mouse & Trackpad (iPadOS Indirect Pointer)

    @objc private func handlePointerHover(_ gesture: UIHoverGestureRecognizer) {
        switch gesture.state {
        case .began, .changed:
            if !isHardwarePointerActive {
                isHardwarePointerActive = true
                cursorOverlayView.isHidden = true
            }
            let now = CFAbsoluteTimeGetCurrent()
            if gesture.state == .changed && now - lastHoverDispatchTime < 0.008 {
                return
            }
            lastHoverDispatchTime = now
            let pt = normalizedPoint(atSelfPoint: gesture.location(in: self))
            if touchMode == .trackpad {
                cursorPos = pt
                autoPanViewportForCursorIfNeeded()
                onCursorPosChanged?(pt)
            }
            dispatchMouse(nx: pt.x, ny: pt.y, type: 0, button: 0, clickCount: 0)

        case .ended, .cancelled, .failed:
            isHardwarePointerActive = false
            cursorOverlayView.isHidden = (touchMode != .trackpad)

        default:
            break
        }
    }

    @objc private func handlePointerScroll(_ gesture: UIPanGestureRecognizer) {
        let pt = normalizedPoint(atSelfPoint: gesture.location(in: self))
        let delta = gesture.translation(in: self)
        gesture.setTranslation(.zero, in: self)
        let mapped = remoteScrollDelta(fromCanvasDelta: delta)

        switch gesture.state {
        case .began:
            stopMomentum(emitEndEvent: false)
            dispatchScroll(nx: pt.x, ny: pt.y, dx: mapped.dx, dy: mapped.dy, scrollPhase: 1, momentumPhase: 0)
        case .changed:
            if mapped.dx != 0 || mapped.dy != 0 {
                dispatchScroll(nx: pt.x, ny: pt.y, dx: mapped.dx, dy: mapped.dy, scrollPhase: 2, momentumPhase: 0)
            }
        case .ended, .cancelled, .failed:
            dispatchScroll(nx: pt.x, ny: pt.y, dx: 0, dy: 0, scrollPhase: 4, momentumPhase: 0)
        default:
            break
        }
    }

    private func resolvePointerButton(from event: UIEvent?) -> UInt32 {
        guard let mask = event?.buttonMask else { return 0 }
        if mask.contains(.secondary) { return 1 }
        if mask.contains(.primary) { return 0 }
        if mask.rawValue != 0 { return 2 }
        return 0
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let pointerTouch = touches.first(where: { $0.type == .indirectPointer }) else {
            super.touchesBegan(touches, with: event)
            return
        }
        stopMomentum(emitEndEvent: true)
        if !isHardwarePointerActive {
            isHardwarePointerActive = true
            cursorOverlayView.isHidden = true
        }

        let button = resolvePointerButton(from: event)
        let now = CFAbsoluteTimeGetCurrent()
        let selfPt = pointerTouch.location(in: self)
        if button == lastPointerDownButton
            && now - lastPointerDownTime < 0.36
            && hypot(selfPt.x - lastPointerDownPoint.x, selfPt.y - lastPointerDownPoint.y) < 12.0 {
            activePointerClickCount = min(activePointerClickCount + 1, 3)
        } else {
            activePointerClickCount = 1
        }
        lastPointerDownTime = now
        lastPointerDownPoint = selfPt
        lastPointerDownButton = button

        activePointerTouch = pointerTouch
        activePointerButton = button

        let pt = normalizedPoint(atSelfPoint: selfPt)
        if touchMode == .trackpad {
            cursorPos = pt
            onCursorPosChanged?(pt)
        }
        dispatchMouse(nx: pt.x, ny: pt.y, type: 0, button: button, clickCount: 0)
        dispatchMouse(nx: pt.x, ny: pt.y, type: 1, button: button, clickCount: activePointerClickCount)
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let pointerTouch = activePointerTouch, touches.contains(pointerTouch) else {
            super.touchesMoved(touches, with: event)
            return
        }
        let pt = normalizedPoint(atSelfPoint: pointerTouch.location(in: self))
        if touchMode == .trackpad {
            cursorPos = pt
            autoPanViewportForCursorIfNeeded()
            onCursorPosChanged?(pt)
        }
        dispatchMouse(nx: pt.x, ny: pt.y, type: 3, button: activePointerButton, clickCount: activePointerClickCount)
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let pointerTouch = activePointerTouch, touches.contains(pointerTouch) else {
            super.touchesEnded(touches, with: event)
            return
        }
        let pt = normalizedPoint(atSelfPoint: pointerTouch.location(in: self))
        dispatchMouse(nx: pt.x, ny: pt.y, type: 2, button: activePointerButton, clickCount: activePointerClickCount)
        activePointerTouch = nil
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let pointerTouch = activePointerTouch, touches.contains(pointerTouch) else {
            super.touchesCancelled(touches, with: event)
            return
        }
        let pt = normalizedPoint(atSelfPoint: pointerTouch.location(in: self))
        dispatchMouse(nx: pt.x, ny: pt.y, type: 2, button: activePointerButton, clickCount: activePointerClickCount)
        activePointerTouch = nil
    }

    // MARK: - UIGestureRecognizerDelegate

    func gestureRecognizer(
        _ gestureRecognizer: UIGestureRecognizer,
        shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer
    ) -> Bool {
        if gestureRecognizer === momentumBrakeObserver || otherGestureRecognizer === momentumBrakeObserver {
            return true
        }
        if (gestureRecognizer === pinchRecognizer && otherGestureRecognizer === twoFingerPanRecognizer)
            || (gestureRecognizer === twoFingerPanRecognizer && otherGestureRecognizer === pinchRecognizer) {
            return true
        }
        if (gestureRecognizer === holdTapSecondaryRecognizer && otherGestureRecognizer === longPressRecognizer)
            || (gestureRecognizer === longPressRecognizer && otherGestureRecognizer === holdTapSecondaryRecognizer) {
            return true
        }
        return false
    }
}
