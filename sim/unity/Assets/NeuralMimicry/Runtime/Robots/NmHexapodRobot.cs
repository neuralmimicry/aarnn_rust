// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
// NmHexapodRobot.cs — Unity C# MonoBehaviour for the Freenove Big Hexapod robot.
// Compatible with Unity 2022.3 LTS+.
//
// Sensor channels (32 base + camera):
//   [00-17]  18 joint position sensors (6 legs × 3 joints: coxa, femur, tibia)
//   [18-23]   6 foot contact sensors (one per leg)
//   [24-26]   3 accelerometer channels (XYZ)
//   [27-29]   3 gyro channels (XYZ)
//   [30-31]   2 camera event channels: ON then OFF
//   [32]      1 ultrasonic left  (normalised nearness)
//   [33]      1 ultrasonic right (normalised nearness)
//     The left/right pair is the head's single HC-SR04: transmitter and
//     receiver 13 mm either side of centre, both facing forward, as the
//     generated twin (hex_s_27/28) and the Webots proto. There is no rear
//     sonar. On the real robot both channels read the one transducer.
//     Default total = 34
//
// Actuator channels (18 total):
//   [00-17]  6 legs × 3 joints (coxa, femur, tibia) = 18 joint drives

using System;
using UnityEngine;

namespace NeuralMimicry
{
    /// <summary>
    /// NeuralMimicry-controlled simulation of the Freenove Big Hexapod robot.
    /// Six legs, each with three revolute joints (coxa, femur, tibia), are driven
    /// by 18 actuator channels.  Sensor modalities mirror the Webots hexapod
    /// controller: per-joint position, foot contact, IMU, two ultrasonic rangers,
    /// and a downsampled event camera.
    /// </summary>
    [RequireComponent(typeof(ArticulationBody))]
    public sealed class NmHexapodRobot : NmRobotBase
    {
        // ------------------------------------------------------------------ //
        // Constants
        // ------------------------------------------------------------------ //

        private const int NumLegs         = 6;
        private const int JointsPerLeg    = 3;  // coxa, femur, tibia
        private const int NumLegJoints    = NumLegs * JointsPerLeg; // 18
        private const int NumFootSensors  = NumLegs;                 // 6
        private const int NumAccel        = 3;
        private const int NumGyro         = 3;
        private const int NumUltrasonics  = 2;
        private const int BaseSensors     = NumLegJoints + NumFootSensors
                                            + NumAccel + NumGyro + NumUltrasonics; // 32
        private const int TotalActuators  = NumLegJoints; // 18

        // ------------------------------------------------------------------ //
        // Inspector
        // ------------------------------------------------------------------ //

        [Header("Body Geometry")]
        // Freenove Big Hexapod (FNK0052), the same constants as every other
        // engine's twin (scripts/embodiment_legacy.py HEX_CHASSIS, HEX_LINKS,
        // HEX_MOUNTS, HEX_LINK_MASS; pinned by scripts/qa/test_simulator_content.py).
        [SerializeField, Tooltip("Body box half-extents (x=half-width, y=half-height, z=half-length).")]
        private Vector3 _bodyHalfExtents = new Vector3(0.070f, 0.028f, 0.085f);

        [SerializeField, Tooltip("Leg segment lengths: [0]=coxa, [1]=femur, [2]=tibia (metres).")]
        private float[] _legLengths = { 0.033f, 0.090f, 0.110f };

        [SerializeField, Tooltip("Leg segment masses: [0]=coxa (femur servo), [1]=femur (tibia servo), [2]=tibia (kg).")]
        private float[] _legMasses = { 0.070f, 0.075f, 0.025f };

        // Leg mounts per row (front, mid, rear) on the left side, in the twin's
        // body frame (x forward, y left, metres) and the leg's outward heading
        // from forward (degrees); the right side mirrors them.
        private static readonly Vector2[] MountXY      = { new Vector2(0.076f, 0.055f), new Vector2(0f, 0.085f), new Vector2(-0.076f, 0.055f) };
        private static readonly float[]   MountYawDeg  = { 36f, 90f, 144f };

        [SerializeField, Tooltip("Leg segment radius for capsule colliders (metres).")]
        private float _legRadius = 0.008f;

        [Header("Joint Limits (degrees)")]
        // The servos' 0..180 deg span about the calibration pose, as the
        // twin's +-pi/2 control range.
        [SerializeField, Range(10f, 90f)] private float _coxaLimit  = 90f;
        [SerializeField, Range(10f, 90f)] private float _femurLimit = 90f;
        [SerializeField, Range(10f, 90f)] private float _tibiaLimit = 90f;

        [Header("Drive Parameters")]
        [SerializeField] private float _driveStiffness = 600f;
        [SerializeField] private float _driveDamping   = 50f;

        [Header("Sensors")]
        [SerializeField, Tooltip("Maximum ultrasonic range (metres): the twin's 3 m HC-SR04 table.")]
        private float _ultrasonicMaxDist = 3.0f;

        [SerializeField, Tooltip("Accelerometer normalisation divisor (m/s²).")]
        private float _accelMax = 20f;

        [SerializeField, Tooltip("Gyro normalisation divisor (rad/s).")]
        private float _gyroMax = 10f;

        [SerializeField, Tooltip("Layer mask for ultrasonic raycasts.")]
        private LayerMask _ultrasonicLayerMask = Physics.DefaultRaycastLayers;

        [Header("Camera")]
        [SerializeField, Tooltip("Event camera retina width (pixels).")]
        private int _retinaWidth = 1;

        [SerializeField, Tooltip("Event camera retina height (pixels).")]
        private int _retinaHeight = 1;

        [SerializeField, Tooltip("Pixel brightness threshold for ON/OFF classification.")]
        [Range(0f, 1f)]
        private float _onThreshold = 0.5f;

        // ------------------------------------------------------------------ //
        // Runtime state
        // ------------------------------------------------------------------ //

        // [leg, joint] ArticulationBodies.
        private ArticulationBody[,] _legJoints;

        // Foot contact accumulator.
        private float[] _footForce;

        // Camera.
        private Camera        _cam;
        private RenderTexture _camRT;
        private Texture2D     _readbackTex;

        // IMU state.
        private ArticulationBody _body;
        private Vector3          _prevVelocity;
        private Vector3          _prevBodyPos;

        // Ultrasonic origins (set during body build).
        private Transform _ultraLeftOrigin;
        private Transform _ultraRightOrigin;

        private bool _bodyBuilt;

        // Graded (pulse-density) brain decode: joint i reads channel i with
        // coefficient 1, as sim/content/embodiments/generated/hexapod.json.
        private readonly NmGradedJoints _graded = NmGradedJoints.Identity(TotalActuators);

        // Cached names.
        private string[] _sensorNamesCache;
        private string[] _actuatorNamesCache;

        // ------------------------------------------------------------------ //
        // Abstract property implementations
        // ------------------------------------------------------------------ //

        /// <inheritdoc/>
        public override string[] SensorNames => NmHabitat.Profile(this).sensor_names;
        public override string[] ActuatorNames => NmHabitat.Profile(this).output_names;
        private float previousLuminance;
        private bool hasLuminance;

        // ------------------------------------------------------------------ //
        // MonoBehaviour lifecycle
        // ------------------------------------------------------------------ //

        private void Awake()
        {
            if (_retinaWidth != 1 || _retinaHeight != 1)
                throw new InvalidOperationException("The canonical hexapod profile requires a 1 x 1 ON/OFF retina (34 sensory channels).");
            if (!_bodyBuilt)
                BuildBody();
        }

        private void OnDestroy()
        {
            base.OnDestroy();
            if (_camRT      != null) { _camRT.Release(); UnityEngine.Object.Destroy(_camRT); }
            if (_readbackTex != null) UnityEngine.Object.Destroy(_readbackTex);
        }

        private void OnCollisionStay(Collision col)
        {
            if (_legJoints == null) return;
            for (int l = 0; l < NumLegs; l++)
            {
                var tibia = _legJoints[l, 2];
                if (tibia == null) continue;
                foreach (ContactPoint cp in col.contacts)
                {
                    if (cp.thisCollider.transform == tibia.transform ||
                        cp.thisCollider.transform.IsChildOf(tibia.transform))
                    {
                        _footForce[l] = Mathf.Clamp01(col.impulse.magnitude / 0.05f);
                        break;
                    }
                }
            }
        }

        // ------------------------------------------------------------------ //
        // Body construction
        // ------------------------------------------------------------------ //

        private void BuildBody()
        {
            _legJoints = new ArticulationBody[NumLegs, JointsPerLeg];
            _footForce = new float[NumLegs];

            // Root body.
            _body = GetComponent<ArticulationBody>();
            _body.mass = 1.1f; // kg, chassis (legs add their own)
            if (GetComponent<BoxCollider>() == null)
            {
                var bc = gameObject.AddComponent<BoxCollider>();
                bc.size = _bodyHalfExtents * 2f;
            }

            // Legs 0-2 left (front, mid, rear), 3-5 right, as the twin's
            // output order. Unity: x right, y up, z forward; the twin's body
            // frame: x forward, y left.
            float[] jntLimits = { _coxaLimit, _femurLimit, _tibiaLimit };

            for (int l = 0; l < NumLegs; l++)
            {
                int   row  = l % 3;
                float side = l < 3 ? 1f : -1f; // +1 left
                float yaw  = MountYawDeg[row] * Mathf.Deg2Rad;
                Vector3 mount   = new Vector3(-side * MountXY[row].y, 0f, MountXY[row].x);
                Vector3 outward = new Vector3(-side * Mathf.Sin(yaw), 0f, Mathf.Cos(yaw));

                Transform parent = transform;
                for (int j = 0; j < JointsPerLeg; j++)
                {
                    float len = _legLengths[Mathf.Min(j, _legLengths.Length - 1)];
                    var go = new GameObject($"Leg{l}_Jnt{j}");
                    go.transform.SetParent(parent);
                    // Built in the servos' calibration pose, as the twin: coxa
                    // radial, femur horizontal (both along the leg frame's
                    // +z, outward), tibia vertical (down).
                    if (j == 0)
                    {
                        go.transform.localPosition = mount;
                        go.transform.localRotation = Quaternion.LookRotation(outward, Vector3.up);
                    }
                    else
                    {
                        go.transform.localPosition = new Vector3(0f, 0f, _legLengths[j - 1]);
                        go.transform.localRotation = Quaternion.identity;
                    }

                    var col = go.AddComponent<CapsuleCollider>();
                    col.radius    = _legRadius;
                    col.height    = len;
                    col.direction = j < 2 ? 2 : 1; // coxa, femur outward (Z); tibia down (Y)
                    col.center    = j < 2 ? new Vector3(0f, 0f, 0.5f * len) : new Vector3(0f, -0.5f * len, 0f);

                    var ab = go.AddComponent<ArticulationBody>();
                    ab.mass      = _legMasses[j];
                    ab.jointType = ArticulationJointType.RevoluteJoint;
                    // Twin sign conventions: coxa + = counter-clockwise seen
                    // from above (Unity's +Y turns clockwise, so about -Y);
                    // femur + lifts on the left, drops on the right; tibia +
                    // swings the foot outward on the left, inward on the
                    // right (Unity's +X turns +Z down: the left side uses -X).
                    ab.anchorRotation = j == 0 ? Quaternion.Euler(0f, 0f, -90f)
                                      : side > 0f ? Quaternion.Euler(0f, 180f, 0f)
                                      : Quaternion.identity;
                    ab.xDrive    = MakeDrive(jntLimits[j]);
                    ab.linearLockX = ArticulationDofLock.LockedMotion;
                    ab.linearLockY = ArticulationDofLock.LockedMotion;
                    ab.linearLockZ = ArticulationDofLock.LockedMotion;

                    _legJoints[l, j] = ab;
                    parent = go.transform;
                }
            }

            // HC-SR04 on the Freenove head (embodiment_legacy HEX_HEAD sonar:
            // 0.105 m forward, 0.013 m either side, 0.06 m up), both
            // transducers facing forward. Unity: x right, y up, z forward.
            _ultraLeftOrigin  = CreateMount("UltraLeft",
                new Vector3(-0.013f, 0.06f, 0.105f));
            _ultraRightOrigin = CreateMount("UltraRight",
                new Vector3(0.013f, 0.06f, 0.105f));

            // Head camera.
            SetupCamera();

            _prevVelocity = Vector3.zero;
            _prevBodyPos  = transform.position;
            _bodyBuilt    = true;
        }

        private ArticulationDrive MakeDrive(float limitDeg)
        {
            return new ArticulationDrive
            {
                stiffness  = _driveStiffness,
                damping    = _driveDamping,
                forceLimit = float.MaxValue,
                lowerLimit = -limitDeg,
                upperLimit =  limitDeg,
                target     = 0f
            };
        }

        private Transform CreateMount(string name, Vector3 localPos)
        {
            var go = new GameObject(name);
            go.transform.SetParent(transform);
            go.transform.localPosition = localPos;
            go.transform.localRotation = Quaternion.identity;
            return go.transform;
        }

        private void SetupCamera()
        {
            var go = new GameObject("HeadCam");
            go.transform.SetParent(transform);
            // Pi camera on the Freenove head (HEX_HEAD camera: 0.10 m
            // forward, 0.085 m up).
            go.transform.localPosition = new Vector3(0f, 0.085f, 0.10f);
            go.transform.localRotation = Quaternion.identity;

            _camRT = new RenderTexture(_retinaWidth, _retinaHeight, 16,
                                       RenderTextureFormat.ARGB32);
            _camRT.filterMode = FilterMode.Point;
            _camRT.Create();

            _cam                  = go.AddComponent<Camera>();
            _cam.targetTexture    = _camRT;
            _cam.fieldOfView      = 90f;
            _cam.nearClipPlane    = 0.01f;
            _cam.farClipPlane     = 5f;

            _readbackTex = new Texture2D(_retinaWidth, _retinaHeight,
                                         TextureFormat.RGB24, false);
        }

        // ------------------------------------------------------------------ //
        // Sensor collection
        // ------------------------------------------------------------------ //

        /// <inheritdoc/>
        protected override float[] CollectSensors()
        {
            if (_legJoints == null) return Array.Empty<float>();

            int pixCount = _retinaWidth * _retinaHeight;
            var sensors  = new float[BaseSensors + 2 * pixCount];
            int idx = 0;

            // --- Leg joint positions [00..17].
            for (int l = 0; l < NumLegs; l++)
                for (int j = 0; j < JointsPerLeg; j++)
                    sensors[idx++] = ReadArticulationNorm(_legJoints[l, j], 0);

            // --- Foot contacts [18..23].
            for (int l = 0; l < NumLegs; l++)
            {
                sensors[idx++] = _footForce[l];
                _footForce[l]  = Mathf.Max(0f, _footForce[l] - Time.fixedDeltaTime * 8f);
            }

            // --- Accelerometer [24..26].
            float dt = Time.fixedDeltaTime > 0f ? Time.fixedDeltaTime : 0.02f;
            Vector3 vel   = _body.velocity;
            Vector3 accel = (vel - _prevVelocity) / dt;
            _prevVelocity = vel;
            sensors[idx++] = Mathf.Clamp01((accel.x + _accelMax) / (2f * _accelMax));
            sensors[idx++] = Mathf.Clamp01((accel.y + _accelMax) / (2f * _accelMax));
            sensors[idx++] = Mathf.Clamp01((accel.z + _accelMax) / (2f * _accelMax));

            // --- Gyro [27..29].
            Vector3 angVel = _body.angularVelocity;
            sensors[idx++] = Mathf.Clamp01((angVel.x + _gyroMax) / (2f * _gyroMax));
            sensors[idx++] = Mathf.Clamp01((angVel.y + _gyroMax) / (2f * _gyroMax));
            sensors[idx++] = Mathf.Clamp01((angVel.z + _gyroMax) / (2f * _gyroMax));

            // Canonical camera ON/OFF at 30/31, then left/right sonar at 32/33.
            FillCameraEvents(sensors, 30, 31, 1);
            sensors[32] = UltrasonicReading(_ultraLeftOrigin);
            sensors[33] = UltrasonicReading(_ultraRightOrigin);

            return sensors;
        }

        // The HC-SR04 beam: the centre ray and a ring of six at the twin's
        // 7.5 degree half-angle (the Webots sensor's 15 degree aperture); the
        // nearest echo wins.
        private const float UltrasonicHalfAngleDeg = 7.5f;

        private float UltrasonicReading(Transform origin)
        {
            if (origin == null) return 0f;
            float d = _ultrasonicMaxDist;
            Vector3 tilted = Quaternion.AngleAxis(UltrasonicHalfAngleDeg, origin.up) * origin.forward;
            for (int r = 0; r < 7; r++)
            {
                Vector3 dir = r == 0 ? origin.forward
                                     : Quaternion.AngleAxis(60f * (r - 1), origin.forward) * tilted;
                if (Physics.Raycast(origin.position, dir.normalized, out RaycastHit hit,
                                    d, _ultrasonicLayerMask, QueryTriggerInteraction.Ignore))
                    d = Mathf.Min(d, hit.distance);
            }
            return 1f - Mathf.Clamp01(d / _ultrasonicMaxDist);
        }

        private void FillCameraEvents(float[] sensors, int onStart, int offStart, int pixCount)
        {
            if (_cam == null || _camRT == null || pixCount == 0) return;
            _cam.Render();
            var prevRT = RenderTexture.active;
            RenderTexture.active = _camRT;
            _readbackTex.ReadPixels(new Rect(0, 0, _retinaWidth, _retinaHeight), 0, 0, false);
            _readbackTex.Apply(false);
            RenderTexture.active = prevRT;

            Color32[] pixels = _readbackTex.GetPixels32();
            for (int p = 0; p < Mathf.Min(pixCount, pixels.Length); p++)
            {
                float bright = pixels[p].r / 255f * 0.2126f +
                               pixels[p].g / 255f * 0.7152f +
                               pixels[p].b / 255f * 0.0722f;
                float delta = hasLuminance ? bright - previousLuminance : 0f;
                sensors[onStart + p] = Mathf.Clamp01(delta);
                sensors[offStart + p] = Mathf.Clamp01(-delta);
                previousLuminance = bright; hasLuminance = true;
            }
        }

        // ------------------------------------------------------------------ //
        // Actuator application
        // ------------------------------------------------------------------ //

        /// <inheritdoc/>
        protected override void ApplyActuators(float[] outputs)
        {
            if (_legJoints == null || outputs == null) return;
            if (IsGraded)
            {
                // Reference linear decode (actuation.rs): activation 0..1 spans
                // the joint range and joints stay driven at activation 0. The
                // range is this body's own drive limit (coxa/femur/tibia
                // +-60/80/100 deg), not hexapod.json's control_range
                // ([-0.7,0.7], [-1.4,-0.2], [-1.9,-0.5] rad).
                if (FreshFrame)
                {
                    _graded.Accept(outputs);
                    _graded.Advance();
                }
                for (int i = 0; i < TotalActuators; i++)
                    DriveArticulationNorm(_legJoints[i / JointsPerLeg, i % JointsPerLeg],
                                          (float)_graded.Normalized(i), 0);
                return;
            }
            int idx = 0;
            for (int l = 0; l < NumLegs; l++)
                for (int j = 0; j < JointsPerLeg; j++, idx++)
                {
                    if (idx >= outputs.Length) return;
                    DriveArticulationActivation(_legJoints[l, j], outputs[idx], 0);
                }
        }

        /// <inheritdoc/>
        protected override void ResetGradedDecode() => _graded.Reset();
    }
}
