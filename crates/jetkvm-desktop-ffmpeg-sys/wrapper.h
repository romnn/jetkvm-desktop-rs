// The headers whose declarations `jetkvm-desktop-video` uses: the decoder, the hardware device and
// frame contexts, `EAGAIN`, whose value FFmpeg's errors negate, and on Linux the Vulkan device and
// frames that its `vulkan` backend shares.
#include <errno.h>
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
#ifdef __linux__
#include <libavutil/hwcontext_vulkan.h>
#endif
