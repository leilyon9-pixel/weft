import json
import sys

import bpy
from mathutils import Vector


def render_preview(path):
    scene = bpy.context.scene
    depsgraph = bpy.context.evaluated_depsgraph_get()
    bounds = []
    for entry in depsgraph.object_instances:
        obj = entry.object
        if obj.type in {"MESH", "CURVE", "SURFACE", "FONT", "META"} and not obj.hide_render:
            bounds.extend(entry.matrix_world @ Vector(point) for point in obj.bound_box)

    if not bounds:
        raise ValueError("场景中没有可用于预览的几何体")
    minimum = Vector([min(point[axis] for point in bounds) for axis in range(3)])
    maximum = Vector([max(point[axis] for point in bounds) for axis in range(3)])
    center = (minimum + maximum) / 2
    radius = max((maximum - minimum).length / 2, 0.001)
    direction = Vector((1.5, -2.0, 1.25)).normalized()

    camera = bpy.data.cameras.new("PiNode Preview")
    camera.type = "ORTHO"
    camera.ortho_scale = 2.5 * radius
    camera.clip_start = max(0.00001, radius / 1000)
    camera.clip_end = max(100.0, radius * 10)
    camera_obj = bpy.data.objects.new("PiNode Preview", camera)
    scene.collection.objects.link(camera_obj)
    camera_obj.location = center + direction * 3 * radius
    camera_obj.rotation_euler = (-direction).to_track_quat("-Z", "Y").to_euler()
    scene.camera = camera_obj

    scene.render.engine = "BLENDER_WORKBENCH"
    scene.display.shading.light = "STUDIO"
    scene.display.shading.color_type = "MATERIAL"
    scene.display.shading.show_shadows = True
    scene.display.shading.show_cavity = True
    scene.display.shading.background_type = "WORLD"
    scene.render.use_compositing = False
    scene.render.use_sequencer = False
    scene.render.film_transparent = False
    scene.render.resolution_x = scene.render.resolution_y = 360
    scene.render.resolution_percentage = 100
    scene.render.pixel_aspect_x = scene.render.pixel_aspect_y = 1
    scene.render.image_settings.file_format = "PNG"
    scene.render.image_settings.color_mode = "RGBA"
    scene.render.filepath = path
    if "FINISHED" not in bpy.ops.render.render(write_still=True):
        raise RuntimeError("Blender 未完成预览渲染")


out, preview = sys.argv[sys.argv.index("--") + 1:]
result = bpy.ops.export_scene.gltf(filepath=out, export_format="GLB")
if "FINISHED" not in result:
    raise RuntimeError("Blender did not finish GLB export")

info = {"version": bpy.app.version_string, "scene": bpy.context.scene.name, "preview": False}
try:
    render_preview(preview)
    info["preview"] = True
except Exception as error:
    info["preview_error"] = str(error)
print("PINODE_RESULT " + json.dumps(info), flush=True)
