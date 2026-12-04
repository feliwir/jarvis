/*
 * A Vulkan test program for the boot checks: asks the GPU to fill a
 * buffer and reads it back.
 *
 * That takes every part of the way to the host's GPU: the Vulkan loader,
 * the driver it loads (Mesa's Venus), a context of the virtio-gpu driver, the
 * rings shared with the host's renderer, memory of the host mapped here,
 * a submission to the GPU's queue and the wait for it.
 *
 * With VULKAN_CHECK_DEBUG set it names every call it makes and turns the
 * driver's log on.
 *
 * Exits with 0 when the GPU did it, 2 when there is no GPU to ask (no
 * render capability, or a host without Vulkan for guests), 1 when
 * something failed on the way.
 */

#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <vulkan/vulkan.h>

#define SIZE 65536
#define PATTERN 0x4a525653u

static VkInstance instance;

static bool debug;

static PFN_vkVoidFunction
get(const char *name)
{
   if (debug)
      fprintf(stderr, "vulkan-check: %s\n", name);
   PFN_vkVoidFunction function = vkGetInstanceProcAddr(instance, name);
   if (!function) {
      printf("vulkan-check: the driver has no %s\n", name);
      exit(1);
   }
   return function;
}

#define VK(name) ((PFN_##name)get(#name))

static void
check(VkResult result, const char *what)
{
   if (result != VK_SUCCESS) {
      printf("vulkan-check: cannot %s: %d\n", what, result);
      exit(1);
   }
}

int
main(void)
{
   /* VULKAN_CHECK_DEBUG=1: every call by name, and the driver's log. */
   debug = getenv("VULKAN_CHECK_DEBUG") != NULL;
   if (debug) {
      setenv("VN_DEBUG", "init,result", 0);
      setenv("MESA_LOG_LEVEL", "debug", 0);
   }
   const VkApplicationInfo application = {
      .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
      .pApplicationName = "vulkan-check",
      .apiVersion = VK_API_VERSION_1_1,
   };
   const VkInstanceCreateInfo instance_info = {
      .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
      .pApplicationInfo = &application,
   };
   VkInstance created;
   VkResult result = VK(vkCreateInstance)(&instance_info, NULL, &created);
   if (result != VK_SUCCESS) {
      printf("vulkan-check: no Vulkan here (%d)\n", result);
      return 2;
   }
   instance = created;

   uint32_t count = 1;
   VkPhysicalDevice physical;
   result = VK(vkEnumeratePhysicalDevices)(instance, &count, &physical);
   if ((result != VK_SUCCESS && result != VK_INCOMPLETE) || count == 0) {
      printf("vulkan-check: no GPU (%d)\n", result);
      return 2;
   }
   VkPhysicalDeviceProperties properties;
   VK(vkGetPhysicalDeviceProperties)(physical, &properties);
   printf("vulkan-check: %s, Vulkan %u.%u.%u\n", properties.deviceName,
          VK_API_VERSION_MAJOR(properties.apiVersion),
          VK_API_VERSION_MINOR(properties.apiVersion),
          VK_API_VERSION_PATCH(properties.apiVersion));

   /* Any queue takes transfers. */
   const float priority = 1.0f;
   const VkDeviceQueueCreateInfo queue_info = {
      .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
      .queueFamilyIndex = 0,
      .queueCount = 1,
      .pQueuePriorities = &priority,
   };
   const VkDeviceCreateInfo device_info = {
      .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
      .queueCreateInfoCount = 1,
      .pQueueCreateInfos = &queue_info,
   };
   VkDevice device;
   check(VK(vkCreateDevice)(physical, &device_info, NULL, &device),
         "make a device");
   VkQueue queue;
   VK(vkGetDeviceQueue)(device, 0, 0, &queue);

   const VkBufferCreateInfo buffer_info = {
      .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
      .size = SIZE,
      .usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT,
      .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
   };
   VkBuffer buffer;
   check(VK(vkCreateBuffer)(device, &buffer_info, NULL, &buffer),
         "make a buffer");
   VkMemoryRequirements requirements;
   VK(vkGetBufferMemoryRequirements)(device, buffer, &requirements);

   /* Memory this program can see too. */
   VkPhysicalDeviceMemoryProperties memory_properties;
   VK(vkGetPhysicalDeviceMemoryProperties)(physical, &memory_properties);
   const VkMemoryPropertyFlags wanted = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
                                        VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
   uint32_t type = UINT32_MAX;
   for (uint32_t i = 0; i < memory_properties.memoryTypeCount; i++) {
      if ((requirements.memoryTypeBits & (1u << i)) &&
          (memory_properties.memoryTypes[i].propertyFlags & wanted) ==
             wanted) {
         type = i;
         break;
      }
   }
   if (type == UINT32_MAX) {
      printf("vulkan-check: the GPU has no memory a program can map\n");
      return 1;
   }
   const VkMemoryAllocateInfo allocate_info = {
      .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
      .allocationSize = requirements.size,
      .memoryTypeIndex = type,
   };
   VkDeviceMemory memory;
   check(VK(vkAllocateMemory)(device, &allocate_info, NULL, &memory),
         "allocate memory");
   check(VK(vkBindBufferMemory)(device, buffer, memory, 0), "bind memory");

   const VkCommandPoolCreateInfo pool_info = {
      .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
      .queueFamilyIndex = 0,
   };
   VkCommandPool pool;
   check(VK(vkCreateCommandPool)(device, &pool_info, NULL, &pool),
         "make a command pool");
   const VkCommandBufferAllocateInfo commands_info = {
      .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
      .commandPool = pool,
      .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
      .commandBufferCount = 1,
   };
   VkCommandBuffer commands;
   check(VK(vkAllocateCommandBuffers)(device, &commands_info, &commands),
         "allocate commands");
   const VkCommandBufferBeginInfo begin_info = {
      .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
   };
   check(VK(vkBeginCommandBuffer)(commands, &begin_info), "begin commands");
   VK(vkCmdFillBuffer)(commands, buffer, 0, SIZE, PATTERN);
   check(VK(vkEndCommandBuffer)(commands), "end commands");

   const VkFenceCreateInfo fence_info = {
      .sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
   };
   VkFence fence;
   check(VK(vkCreateFence)(device, &fence_info, NULL, &fence),
         "make a fence");
   const VkSubmitInfo submit_info = {
      .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
      .commandBufferCount = 1,
      .pCommandBuffers = &commands,
   };
   check(VK(vkQueueSubmit)(queue, 1, &submit_info, fence), "submit");
   /* Ten seconds. */
   check(VK(vkWaitForFences)(device, 1, &fence, VK_TRUE, 10000000000ull),
         "wait for the GPU");

   void *mapped;
   check(VK(vkMapMemory)(device, memory, 0, SIZE, 0, &mapped), "map memory");
   const uint32_t *words = mapped;
   size_t filled = 0;
   for (size_t i = 0; i < SIZE / 4; i++)
      filled += words[i] == PATTERN;
   VK(vkUnmapMemory)(device, memory);

   VK(vkDestroyFence)(device, fence, NULL);
   VK(vkDestroyCommandPool)(device, pool, NULL);
   VK(vkDestroyBuffer)(device, buffer, NULL);
   VK(vkFreeMemory)(device, memory, NULL);
   VK(vkDestroyDevice)(device, NULL);
   VK(vkDestroyInstance)(instance, NULL);

   if (filled != SIZE / 4) {
      printf("vulkan-check: the GPU filled %zu of %d words\n", filled,
             SIZE / 4);
      return 1;
   }
   printf("vulkan-check: the GPU filled %d bytes\n", SIZE);
   return 0;
}
