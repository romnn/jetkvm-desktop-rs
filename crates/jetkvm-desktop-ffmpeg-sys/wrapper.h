// The headers whose declarations `jetkvm-desktop-video` uses: the decoder, the hardware device and
// frame contexts, `EAGAIN`, whose value FFmpeg's errors negate, and the Vulkan device and frames
// that its `vulkan` backend shares.
#include <errno.h>
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
#ifdef CALIBRATION
#include <libavformat/avformat.h>
#include <libavutil/opt.h>
#include <libswresample/swresample.h>
#include <libswscale/swscale.h>
#endif
// Before FFmpeg's header, which asks for Vulkan's declarations for Windows.
// The bindings need none of them, and bindgen can fail on the compiler intrinsics in `windows.h`.
#include <vulkan/vulkan.h>
#include <libavutil/hwcontext_vulkan.h>
