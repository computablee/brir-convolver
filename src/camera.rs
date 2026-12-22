//! Webcam head tracking with Apple's frameworks: AVFoundation captures frames, and Apple's Vision
//! (`VNDetectFaceRectanglesRequest`, revision 3) reports each face's yaw and pitch. There is no image processing
//! here; Vision's angles are passed on.

use crate::head::RawPose;
use crate::log::{self, Channel};
use crate::main_queue::on_main;
use block2::RcBlock;
use dispatch2::{DispatchQoS, DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{define_class, msg_send, AnyThread, DefinedClass};
use objc2_av_foundation::*;
use objc2_core_media::CMSampleBuffer;
use objc2_core_video::{
    kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange, CVPixelBufferGetHeight,
    CVPixelBufferGetWidth,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSObject, NSObjectProtocol, NSProcessInfo, NSString};
use objc2_vision::*;
use std::cell::Cell;

#[derive(Clone, PartialEq)]
pub struct Camera {
    pub id: String,
    pub name: String,
}

/// How often the delay is logged, in frames, and after how many the first time.
const REPORT_EVERY: u64 = 1800;
const REPORT_FIRST: u64 = 90;

pub fn uptime() -> f64 {
    NSProcessInfo::processInfo().systemUptime()
}

fn video() -> &'static AVMediaType {
    // SAFETY: a constant exported by AVFoundation.
    unsafe { AVMediaTypeVideo }.expect("AVMediaTypeVideo")
}
pub fn audio() -> &'static AVMediaType {
    // SAFETY: as above.
    unsafe { AVMediaTypeAudio }.expect("AVMediaTypeAudio")
}

fn discovery() -> Vec<Retained<AVCaptureDevice>> {
    // SAFETY: documented AVFoundation calls with constants.
    unsafe {
        let types = [
            AVCaptureDeviceTypeBuiltInWideAngleCamera,
            AVCaptureDeviceTypeExternal,
            AVCaptureDeviceTypeContinuityCamera,
        ];
        AVCaptureDeviceDiscoverySession::discoverySessionWithDeviceTypes_mediaType_position(
            &NSArray::from_slice(&types),
            Some(video()),
            AVCaptureDevicePosition::Unspecified,
        )
        .devices()
        .to_vec()
    }
}

/// Listing cameras doesn't ask for camera access.
pub fn cameras() -> Vec<Camera> {
    // SAFETY: plain getters.
    let camera = |d: &Retained<AVCaptureDevice>| unsafe {
        Camera { id: d.uniqueID().to_string(), name: d.localizedName().to_string() }
    };
    discovery().iter().map(camera).collect()
}

pub fn authorization(media: &AVMediaType) -> AVAuthorizationStatus {
    // SAFETY: called with one of the two media types that can be asked about.
    unsafe { AVCaptureDevice::authorizationStatusForMediaType(media) }
}
pub fn camera_authorization() -> AVAuthorizationStatus {
    authorization(video())
}
pub fn camera_allowed() -> bool {
    camera_authorization() == AVAuthorizationStatus::Authorized
}

/// Shows the macOS prompt (only if the user hasn't answered it yet); `done` runs on the main thread.
pub fn request_access(media: &AVMediaType, done: impl Fn(bool) + Send + Copy + 'static) {
    let block = RcBlock::new(move |granted: Bool| on_main(move || done(granted.as_bool())));
    // SAFETY: the block only hops to the main thread.
    unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(media, &block) }
}
pub fn request_camera_access(done: impl Fn(bool) + Send + Copy + 'static) {
    request_access(video(), done)
}

/// Moves an object to the capture queue.
struct Handoff<T>(T);
// SAFETY: used only for the capture session, whose start and stop may be called from any one thread at a time;
// after configuration they're only called from the (serial) capture queue.
unsafe impl<T> Send for Handoff<T> {}
impl<T> Handoff<T> {
    fn get(&self) -> &T {
        &self.0
    }
}

pub struct FrameIvars {
    request: Retained<VNDetectFaceRectanglesRequest>,
    frames: Cell<u64>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements. The ivars are only touched on the serial capture queue.
    #[unsafe(super(NSObject))]
    #[name = "BRIRFrameReceiver"]
    #[ivars = FrameIvars]
    struct FrameReceiver;

    unsafe impl NSObjectProtocol for FrameReceiver {}

    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for FrameReceiver {
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn frame(&self, _: &AVCaptureOutput, buffer: &CMSampleBuffer, _: &AVCaptureConnection) {
            // Every frame is used: Vision takes about 13 ms, and each one skipped is delay. If it can't keep up, the
            // capture output drops the late ones.
            let received = uptime();
            // SAFETY: the buffer is valid for the duration of the callback.
            let Some(pixels) = (unsafe { buffer.image_buffer() }) else { return };
            let pose = autoreleasepool(|_| largest_face(&self.ivars().request, &pixels));
            on_main(move || crate::state::pose_received(pose));
            let n = self.ivars().frames.get() + 1;
            self.ivars().frames.set(n);
            if n % REPORT_EVERY == REPORT_FIRST {
                // SAFETY: plain getters. Frames are stamped on the same clock as `uptime`.
                let taken = unsafe { buffer.presentation_time_stamp().seconds() };
                let ms = |s: f64| s * 1e3;
                let (camera, vision) = (ms(received - taken), ms(uptime() - received));
                let line = format!("head tracking delay: camera {camera:.0} ms, face detection {vision:.0} ms");
                log::notice(Channel::System, &line);
            }
        }
    }
);

/// Vision's angles for the largest face, which is taken to be the listener's.
fn largest_face(request: &VNDetectFaceRectanglesRequest, pixels: &objc2_core_video::CVPixelBuffer) -> Option<RawPose> {
    // SAFETY: documented Vision calls; the pixel buffer outlives them.
    unsafe {
        let handler = VNImageRequestHandler::initWithCVPixelBuffer_orientation_options(
            VNImageRequestHandler::alloc(),
            pixels,
            objc2_image_io::CGImagePropertyOrientation::Up,
            &NSDictionary::new(),
        );
        let request_ref: &VNRequest = request;
        handler.performRequests_error(&NSArray::from_slice(&[request_ref])).ok()?;
        let area = |f: &VNFaceObservation| {
            let s = f.boundingBox().size;
            s.width * s.height
        };
        let face = request.results()?.to_vec().into_iter().max_by(|a, b| area(a).total_cmp(&area(b)))?;
        let degrees = |n: Retained<NSNumber>| n.as_f64().to_degrees();
        let b = face.boundingBox(); // in fractions of the picture's width and height
        let shape = CVPixelBufferGetHeight(pixels) as f64 / CVPixelBufferGetWidth(pixels).max(1) as f64;
        Some(RawPose {
            yaw: degrees(face.yaw()?),
            pitch: degrees(face.pitch()?),
            x: b.origin.x + b.size.width / 2.0,
            y: (b.origin.y + b.size.height / 2.0) * shape,
        })
    }
}

/// Calls `state::pose_received` on the main thread with Vision's angles for each frame, while running.
pub struct HeadTracker {
    queue: DispatchRetained<DispatchQueue>,
    receiver: Option<Retained<FrameReceiver>>,
    session: Option<Retained<AVCaptureSession>>,
}

impl HeadTracker {
    pub fn new() -> Self {
        let attr = DispatchQueueAttr::with_qos_class(None, DispatchQoS::UserInitiated, 0);
        let queue = DispatchQueue::new("com.phil.brirconvolver.headtracker", Some(&attr));
        HeadTracker { queue, receiver: None, session: None }
    }

    pub fn is_running(&self) -> bool {
        self.session.is_some()
    }

    /// Start capturing from `camera_id` (empty, or a camera that's gone: the default camera). Camera access must
    /// already be granted.
    pub fn start(&mut self, camera_id: &str) -> Result<(), String> {
        self.stop();
        // SAFETY: documented AVFoundation set-up, all on the main thread before the session starts.
        unsafe {
            let all = discovery();
            let dev = all
                .iter()
                .find(|d| d.uniqueID().to_string() == camera_id)
                .cloned()
                .or_else(|| AVCaptureDevice::defaultDeviceWithMediaType(video()))
                .or_else(|| all.first().cloned())
                .ok_or("No camera found.")?;
            let name = dev.localizedName();
            // Center Stage moves the picture along with the face, which hides where the face is. (Only for this app.)
            AVCaptureDevice::setCenterStageControlMode(AVCaptureCenterStageControlMode::App);
            AVCaptureDevice::setCenterStageEnabled(false);
            let s = AVCaptureSession::new();
            s.beginConfiguration();
            for preset in [AVCaptureSessionPreset640x480, AVCaptureSessionPresetLow] {
                if s.canSetSessionPreset(preset) {
                    s.setSessionPreset(preset);
                    break;
                }
            }
            let input = AVCaptureDeviceInput::deviceInputWithDevice_error(&dev)
                .map_err(|e| e.localizedDescription().to_string())?;
            if !s.canAddInput(&input) {
                return Err(format!("{name} can't be used for capture."));
            }
            s.addInput(&input);
            let out = AVCaptureVideoDataOutput::new();
            out.setAlwaysDiscardsLateVideoFrames(true);
            let format = NSNumber::new_u32(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange);
            let key: &NSString = &*(&raw const *kCVPixelBufferPixelFormatTypeKey).cast(); // toll-free bridged
            let format: &AnyObject = &format;
            out.setVideoSettings(Some(&NSDictionary::from_slices(&[key], &[format])));
            let receiver = self.receiver.get_or_insert_with(|| {
                let request = VNDetectFaceRectanglesRequest::new();
                request.setRevision(VNDetectFaceRectanglesRequestRevision3); // the first revision with pitch
                let this = FrameReceiver::alloc().set_ivars(FrameIvars { request, frames: Cell::new(0) });
                msg_send![super(this), init]
            });
            out.setSampleBufferDelegate_queue(Some(ProtocolObject::from_ref(&**receiver)), Some(&self.queue));
            if !s.canAddOutput(&out) {
                return Err(format!("{name} can't deliver video frames."));
            }
            s.addOutput(&out);
            s.commitConfiguration();
            self.session = Some(s.clone());
            // Blocks until the camera is running, so not on the main thread.
            let s = Handoff(s);
            self.queue.exec_async(move || s.get().startRunning());
            log::notice(Channel::System, &format!("head tracking camera started: {name}"));
        }
        Ok(())
    }

    pub fn stop(&mut self) {
        let Some(s) = self.session.take() else { return };
        let s = Handoff(s);
        // SAFETY: after `startRunning` on the same serial queue.
        self.queue.exec_async(move || unsafe { s.get().stopRunning() });
        log::notice(Channel::System, "head tracking camera stopped");
    }
}
