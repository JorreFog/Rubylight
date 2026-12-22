// SPDX-License-Identifier: GPL-2.0-only
/*
 * Rubylight virtual display: module, device and power management.
 *
 * The DRM device and its connectors exist from module load on. A connector
 * without a display is a socket without a monitor, and costs nothing but its
 * structures.
 */
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/platform_device.h>

#include <drm/drm_atomic_helper.h>
#include <drm/drm_drv.h>
#include <drm/drm_file.h>
#include <drm/drm_gem_shmem_helper.h>
#include <drm/drm_ioctl.h>
#include <drm/drm_managed.h>
#include <drm/drm_modeset_helper.h>

#include "rvd_drv.h"

#define DRIVER_NAME "rubylight-vdisplay"

bool rvd_cursor_hotspot;
module_param_named(cursor_hotspot, rvd_cursor_hotspot, bool, 0444);
MODULE_PARM_DESC(cursor_hotspot,
	"Give cursor planes hotspot properties. Hides them from compositors that do not know those (default: no)");

bool rvd_linear_only;
module_param_named(linear_only, rvd_linear_only, bool, 0444);
MODULE_PARM_DESC(linear_only,
	"Make compositors render to linear buffers, for consumers on the CPU or another GPU (default: no)");

u32 rvd_user_displays = 12;
module_param_named(user_displays, rvd_user_displays, uint, 0644);
MODULE_PARM_DESC(user_displays,
	"Displays a user without CAP_SYS_ADMIN may have at a time, of 16 (default: 12)");

/* The layout is an interface; a compiler or a careless edit must not move it. */
#define CHECK_SIZE(type, size) static_assert(sizeof(struct type) == (size))
CHECK_SIZE(rvd_info, 136);
CHECK_SIZE(rvd_mode, 24);
CHECK_SIZE(rvd_create, 208);
CHECK_SIZE(rvd_list_entry, 104);
CHECK_SIZE(rvd_list, 32);
CHECK_SIZE(rvd_configure, 96);
CHECK_SIZE(rvd_hdr_metadata, 32);
CHECK_SIZE(rvd_rect, 16);
CHECK_SIZE(rvd_acquire, 528);
CHECK_SIZE(rvd_export, 48);
CHECK_SIZE(rvd_release, 40);
CHECK_SIZE(rvd_cursor, 104);
CHECK_SIZE(rvd_state, 176);
CHECK_SIZE(rvd_color, 128);
CHECK_SIZE(rvd_phase, 88);
CHECK_SIZE(rvd_stats, 192);
static_assert(offsetof(struct rvd_create, modes_ptr) == 8);
static_assert(offsetof(struct rvd_create, generation) == 168);
static_assert(offsetof(struct rvd_acquire, frame_id) == 8);
static_assert(offsetof(struct rvd_acquire, color_serial) == 480);
static_assert(offsetof(struct rvd_state, color_serial) == 72);

DEFINE_DRM_GEM_FOPS(drm_fops);

static int file_open(struct drm_device *drm, struct drm_file *file)
{
	atomic_inc(&to_rvd(drm)->files);
	return 0;
}

static void file_close(struct drm_device *drm, struct drm_file *file)
{
	struct rvd_device *rvd = to_rvd(drm);

	if (atomic_dec_and_test(&rvd->files))
		rvd_kms_forget(rvd);
}

static const struct drm_driver drm_driver = {
	.driver_features = DRIVER_MODESET | DRIVER_ATOMIC | DRIVER_GEM,
	.open = file_open,
	.postclose = file_close,
	.fops = &drm_fops,
	.dumb_create = rvd_dumb_create,
	.gem_prime_import = rvd_gem_prime_import,
	.name = RVD_DRM_DRIVER_NAME,
	.desc = "Rubylight virtual display",
	.major = RVD_ABI_MAJOR,
	.minor = RVD_ABI_MINOR,
};

static const struct drm_driver drm_driver_hotspot = {
	.driver_features = DRIVER_MODESET | DRIVER_ATOMIC | DRIVER_GEM | DRIVER_CURSOR_HOTSPOT,
	.open = file_open,
	.postclose = file_close,
	.fops = &drm_fops,
	.dumb_create = rvd_dumb_create,
	.gem_prime_import = rvd_gem_prime_import,
	.name = RVD_DRM_DRIVER_NAME,
	.desc = "Rubylight virtual display",
	.major = RVD_ABI_MAJOR,
	.minor = RVD_ABI_MINOR,
};

/* The device the control node works on; NULL while none is bound. */
static struct rvd_device *control_device;
static DEFINE_MUTEX(control_lock);

static int control_open(struct inode *inode, struct file *file)
{
	int ret = -ENODEV;

	mutex_lock(&control_lock);
	if (control_device) {
		drm_dev_get(&control_device->drm);
		file->private_data = control_device;
		ret = nonseekable_open(inode, file);
	}
	mutex_unlock(&control_lock);
	return ret;
}

static int control_release(struct inode *inode, struct file *file)
{
	struct rvd_device *rvd = file->private_data;

	drm_dev_put(&rvd->drm);
	return 0;
}

static struct file_operations control_fops;

static struct miscdevice control_node = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = "rubylight-vdisplay",
	.fops = &control_fops,
	/* The packaged udev rule opens it to the user at the seat. */
	.mode = 0600,
};

static void release_workqueue(struct drm_device *drm, void *data)
{
	destroy_workqueue(data);
}

static void release_users(struct drm_device *drm, void *data)
{
	struct rvd_device *rvd = data;

	rvd_free_users(rvd);
	mutex_destroy(&rvd->lock);
}

static int rvd_probe(struct platform_device *pdev)
{
	struct rvd_device *rvd;
	int ret;

	rvd = devm_drm_dev_alloc(&pdev->dev,
				 rvd_cursor_hotspot ? &drm_driver_hotspot : &drm_driver,
				 struct rvd_device, drm);
	if (IS_ERR(rvd))
		return PTR_ERR(rvd);
	platform_set_drvdata(pdev, rvd);

	mutex_init(&rvd->lock);
	INIT_LIST_HEAD(&rvd->users);
	ret = drmm_add_action_or_reset(&rvd->drm, release_users, rvd);
	if (ret)
		return ret;
	rvd->commits = alloc_workqueue("rubylight-commit", WQ_UNBOUND | WQ_HIGHPRI, 0);
	if (!rvd->commits)
		return -ENOMEM;
	ret = drmm_add_action_or_reset(&rvd->drm, release_workqueue, rvd->commits);
	if (ret)
		return ret;
	rvd->grace = alloc_workqueue("rubylight-grace", WQ_UNBOUND, 0);
	if (!rvd->grace)
		return -ENOMEM;
	ret = drmm_add_action_or_reset(&rvd->drm, release_workqueue, rvd->grace);
	if (ret)
		return ret;
	ret = rvd_kms_init(rvd);
	if (ret)
		return ret;
	ret = drm_dev_register(&rvd->drm, 0);
	if (ret)
		return ret;

	mutex_lock(&control_lock);
	control_device = rvd;
	mutex_unlock(&control_lock);
	return 0;
}

static void rvd_remove(struct platform_device *pdev)
{
	struct rvd_device *rvd = platform_get_drvdata(pdev);

	mutex_lock(&control_lock);
	control_device = NULL;
	mutex_unlock(&control_lock);

	rvd_unplug_all(rvd);
	drm_dev_unplug(&rvd->drm);
	drm_atomic_helper_shutdown(&rvd->drm);
	flush_workqueue(rvd->commits);
	rvd_kms_fini(rvd);
}

static void rvd_shutdown(struct platform_device *pdev)
{
	struct rvd_device *rvd = platform_get_drvdata(pdev);

	drm_atomic_helper_shutdown(&rvd->drm);
}

static int rvd_suspend(struct device *dev)
{
	struct rvd_device *rvd = dev_get_drvdata(dev);

	return drm_mode_config_helper_suspend(&rvd->drm);
}

static int rvd_resume(struct device *dev)
{
	struct rvd_device *rvd = dev_get_drvdata(dev);

	return drm_mode_config_helper_resume(&rvd->drm);
}

static DEFINE_SIMPLE_DEV_PM_OPS(rvd_pm_ops, rvd_suspend, rvd_resume);

static struct platform_driver rvd_driver = {
	.probe = rvd_probe,
	.remove = rvd_remove,
	.shutdown = rvd_shutdown,
	.driver = {
		.name = DRIVER_NAME,
		.pm = pm_sleep_ptr(&rvd_pm_ops),
	},
};

static struct platform_device *rvd_pdev;

static int __init rvd_init(void)
{
	int ret;

	control_fops = rvd_control_fops;
	control_fops.open = control_open;
	control_fops.release = control_release;

	ret = platform_driver_register(&rvd_driver);
	if (ret)
		return ret;
	rvd_pdev = platform_device_register_simple(DRIVER_NAME, PLATFORM_DEVID_NONE, NULL, 0);
	if (IS_ERR(rvd_pdev)) {
		ret = PTR_ERR(rvd_pdev);
		goto err_driver;
	}
	if (!platform_get_drvdata(rvd_pdev)) {
		ret = -ENODEV;
		goto err_device;
	}
	ret = misc_register(&control_node);
	if (ret)
		goto err_device;
	return 0;

err_device:
	platform_device_unregister(rvd_pdev);
err_driver:
	platform_driver_unregister(&rvd_driver);
	return ret;
}

static void __exit rvd_exit(void)
{
	misc_deregister(&control_node);
	platform_device_unregister(rvd_pdev);
	platform_driver_unregister(&rvd_driver);
}

module_init(rvd_init);
module_exit(rvd_exit);

MODULE_DESCRIPTION("Rubylight virtual display");
MODULE_AUTHOR("Rubylight contributors");
MODULE_LICENSE("GPL");
MODULE_IMPORT_NS("DMA_BUF");
MODULE_VERSION(RVD_VERSION);
