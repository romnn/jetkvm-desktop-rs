// The headers whose declarations `jetkvm-desktop-video` uses: the decoder, the hardware device and
// frame contexts, `EAGAIN`, whose value FFmpeg's errors negate, and the Vulkan device and frames
// that its `vulkan` backend shares.
#include <errno.h>
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
// Included here first, Vulkan's header leaves out the part for Windows, which FFmpeg's header asks
// for without using it, and which takes in `windows.h` with compiler intrinsics that only the
// clang they came with can parse.
#include <vulkan/vulkan.h>
#include <libavutil/hwcontext_vulkan.h>
