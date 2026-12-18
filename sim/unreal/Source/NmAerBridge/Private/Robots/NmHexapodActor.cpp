// SPDX-FileCopyrightText: NEURALMIMICRY LTD
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.

#include "Robots/NmHexapodActor.h"
#include "NmSharedContent.h"

#include "Components/StaticMeshComponent.h"
#include "Components/SceneCaptureComponent2D.h"
#include "Engine/TextureRenderTarget2D.h"
#include "PhysicsEngine/PhysicsConstraintComponent.h"
#include "Engine/World.h"
#include "UObject/ConstructorHelpers.h"

// ============================================================================
// UNmHexapodComponent
// ============================================================================

UNmHexapodComponent::UNmHexapodComponent()
{
    BrainId = TEXT("hexapod");
    PrimaryComponentTick.bCanEverTick = true;
}

// ----------------------------------------------------------------------------
// CollectSensors — 34 channels
// [0..17]  18 joint positions (6×3 legs)
// [18..23] 6 foot contacts
// [24..26] 3 body accelerometer (velocity derivative)
// [27..29] 3 body gyro
// [30..31] 2 camera event channels
// [32..33] 2 sonar (left/right): the head's single HC-SR04, both transducers
//          facing forward, as the generated twin and the Webots proto
// ----------------------------------------------------------------------------

void UNmHexapodComponent::CollectSensors(TArray<float>& OutSensors)
{
    OutSensors.SetNumZeroed(NumSensors);

    AActor* Owner = GetOwner();
    UWorld* World = GetWorld();
    if (!Owner || !World)
    {
        return;
    }

    // --- Joint positions [0..17] via current joint angle (deg) ---
    constexpr float MaxJointDeg = 180.f;
    for (int32 j = 0; j < LegJoints.Num() && j < NumJoints; ++j)
    {
        UPhysicsConstraintComponent* Joint = LegJoints[j];
        if (Joint)
        {
            const float AngleDeg = FMath::Max3(FMath::Abs(Joint->GetCurrentTwist()),
                                               FMath::Abs(Joint->GetCurrentSwing1()),
                                               FMath::Abs(Joint->GetCurrentSwing2()));
            OutSensors[j] = FMath::Clamp(AngleDeg / MaxJointDeg, 0.f, 1.f);
        }
    }

    // --- Foot contacts [18..23] ---
    for (int32 f = 0; f < NumLegs; ++f)
    {
        OutSensors[NumJoints + f] = FootContacts[f] ? 1.f : 0.f;
        FootContacts[f] = false;
    }

    // --- Body accelerometer [24..26] ---
    if (BodyMesh)
    {
        const FVector LinVel = BodyMesh->GetPhysicsLinearVelocity();
        constexpr float MaxAccelCmS = 300.f;
        OutSensors[24] = FMath::Clamp((LinVel.X - PrevLinearVel.X) / MaxAccelCmS, -1.f, 1.f) * 0.5f + 0.5f;
        OutSensors[25] = FMath::Clamp((LinVel.Y - PrevLinearVel.Y) / MaxAccelCmS, -1.f, 1.f) * 0.5f + 0.5f;
        OutSensors[26] = FMath::Clamp((LinVel.Z - PrevLinearVel.Z) / MaxAccelCmS, -1.f, 1.f) * 0.5f + 0.5f;
        PrevLinearVel = LinVel;
    }

    // --- Body gyro [27..29] ---
    if (BodyMesh)
    {
        const FVector AngVel = BodyMesh->GetPhysicsAngularVelocityInDegrees();
        constexpr float MaxAngVelDegS = 360.f;
        OutSensors[27] = FMath::Clamp(AngVel.X / MaxAngVelDegS, -1.f, 1.f) * 0.5f + 0.5f;
        OutSensors[28] = FMath::Clamp(AngVel.Y / MaxAngVelDegS, -1.f, 1.f) * 0.5f + 0.5f;
        OutSensors[29] = FMath::Clamp(AngVel.Z / MaxAngVelDegS, -1.f, 1.f) * 0.5f + 0.5f;
        PrevAngularVel = AngVel;
    }

    // --- Sonar left/right [32..33]: the head HC-SR04 (HEX_HEAD sonar: 10.5 cm
    // forward, 1.3 cm either side, 6 cm up), both transducers facing forward.
    // Each beam is the centre ray and a ring of six at the twin's 7.5 deg
    // half-angle (the Webots sensor's 15 deg aperture); the nearest echo wins.
    if (BodyMesh)
    {
        const FVector BodyLoc     = BodyMesh->GetComponentLocation();
        const FVector ForwardDir  = BodyMesh->GetForwardVector();
        const FVector RightDir    = BodyMesh->GetRightVector();
        const FVector UpDir       = BodyMesh->GetUpVector();
        const ANmHexapodActor* HexActor = Cast<ANmHexapodActor>(Owner);
        const float MaxRange = HexActor ? HexActor->MaxSonarRangeCm : 300.f;
        static constexpr float SonarHalfAngleDeg = 7.5f;
        // Unreal: X forward, Y right, Z up; the left transducer is at -Y.
        const FVector SonarOffsetCm[2] = { FVector(10.5f, -1.3f, 6.0f), FVector(10.5f, 1.3f, 6.0f) };

        auto TraceNearness = [&](const FVector& Offset) -> float
        {
            const FVector Origin = BodyLoc + ForwardDir * Offset.X + RightDir * Offset.Y + UpDir * Offset.Z;
            const FVector Tilted = ForwardDir.RotateAngleAxis(SonarHalfAngleDeg, UpDir);
            float Nearest = MaxRange;
            for (int32 r = 0; r < 7; ++r)
            {
                const FVector Dir = (r == 0) ? ForwardDir : Tilted.RotateAngleAxis(60.f * (r - 1), ForwardDir);
                FHitResult Hit;
                FCollisionQueryParams Params; Params.AddIgnoredActor(Owner);
                if (World->LineTraceSingleByChannel(Hit, Origin, Origin + Dir * Nearest, ECC_Visibility, Params))
                {
                    Nearest = FMath::Min(Nearest, Hit.Distance);
                }
            }
            return 1.f - (Nearest / MaxRange);
        };

        OutSensors[32] = TraceNearness(SonarOffsetCm[0]); // left
        OutSensors[33] = TraceNearness(SonarOffsetCm[1]); // right
    }

    // --- Camera event channels [30..31]: luminance delta as on/off events ---
    if (HeadCamera && HeadCamera->TextureTarget)
    {
        FRenderTarget* RT = HeadCamera->TextureTarget->GameThread_GetRenderTargetResource();
        if (RT)
        {
            TArray<FColor> Pixels;
            if (RT->ReadPixels(Pixels) && Pixels.Num() > 0)
            {
                // Mean luminance from full image
                float TotalLum = 0.f;
                for (const FColor& Px : Pixels)
                {
                    TotalLum += (Px.R + Px.G + Px.B) / (3.f * 255.f);
                }
                const float MeanLum = TotalLum / Pixels.Num();

                // Event channels: +change and -change
                const float Delta = MeanLum - PrevLuminance[0];
                OutSensors[30] = FMath::Clamp(Delta, 0.f, 1.f);    // positive event
                OutSensors[31] = FMath::Clamp(-Delta, 0.f, 1.f);   // negative event
                PrevLuminance[0] = MeanLum;
            }
        }
    }
}

// ----------------------------------------------------------------------------
// ApplyActuators — 18 channels (6×3 joints)
// ----------------------------------------------------------------------------

void UNmHexapodComponent::ApplyActuators(const TArray<float>& Actuators)
{
    if (Actuators.Num() < NumActuators)
    {
        return;
    }

    constexpr float MaxAngleDeg = 90.f;
    if (IsGraded())
    {
        // Reference linear decode (actuation.rs): activation 0..1 spans the
        // joint's command range and joints stay driven at activation 0. The
        // range is this body's own +-MaxAngleDeg pitch command (the Swing2
        // limit is 55 deg); hexapod.json's control_range is +-1.5708 rad
        // (the Freenove servos' 0..180 deg span).
        if (IsFreshFrame())
        {
            GradedJoints.Accept(Actuators.GetData(), static_cast<size_t>(Actuators.Num()));
            GradedJoints.Advance();
        }
        for (int32 j = 0; j < LegJoints.Num() && j < NumJoints; ++j)
        {
            if (UPhysicsConstraintComponent* Joint = LegJoints[j])
            {
                const float Target = static_cast<float>(
                    GradedJoints.Target(static_cast<size_t>(j), -MaxAngleDeg, MaxAngleDeg));
                Joint->SetAngularOrientationTarget(FRotator(Target, 0.f, 0.f));
            }
        }
        return;
    }
    for (int32 j = 0; j < LegJoints.Num() && j < NumJoints; ++j)
    {
        UPhysicsConstraintComponent* Joint = LegJoints[j];
        if (Joint)
        {
            const float Target = FMath::Clamp(Actuators[j], -1.f, 1.f) * MaxAngleDeg;
            Joint->SetAngularOrientationTarget(FRotator(Target, 0.f, 0.f));
        }
    }
}

void UNmHexapodComponent::GetSensorNames(TArray<FString>& OutNames) const
{
    NmSharedContent::Channels(TEXT("hexapod"), false, OutNames);
}
void UNmHexapodComponent::GetActuatorNames(TArray<FString>& OutNames) const
{
    NmSharedContent::Channels(TEXT("hexapod"), true, OutNames);
}

// ============================================================================
// ANmHexapodActor
// ============================================================================

ANmHexapodActor::ANmHexapodActor()
{
    PrimaryActorTick.bCanEverTick = false;

    static ConstructorHelpers::FObjectFinder<UStaticMesh> CubeMeshFinder(
        TEXT("/Engine/BasicShapes/Cube.Cube"));
    static ConstructorHelpers::FObjectFinder<UStaticMesh> SphereMeshFinder(
        TEXT("/Engine/BasicShapes/Sphere.Sphere"));
    static ConstructorHelpers::FObjectFinder<UStaticMesh> CylinderMeshFinder(
        TEXT("/Engine/BasicShapes/Cylinder.Cylinder"));

    UStaticMesh* CubeMesh   = CubeMeshFinder.Succeeded()   ? CubeMeshFinder.Object  : nullptr;
    UStaticMesh* SphereMesh = SphereMeshFinder.Succeeded() ? SphereMeshFinder.Object : nullptr;
    UStaticMesh* CylinderMesh = CylinderMeshFinder.Succeeded()
        ? CylinderMeshFinder.Object.Get()
        : nullptr;
    if (!CylinderMesh)
    {
        CylinderMesh = SphereMesh;
    }

    // --- Physics root body (kept minimal and mostly hidden) ---
    BodyMesh = CreateDefaultSubobject<UStaticMeshComponent>(TEXT("Body"));
    BodyMesh->SetStaticMesh(CubeMesh);
    // Freenove Big Hexapod chassis, 17 x 14 x 5.6 cm (embodiment_legacy HEX_CHASSIS).
    BodyMesh->SetWorldScale3D(FVector(0.17f, 0.14f, 0.056f));
    BodyMesh->SetSimulatePhysics(true);
    BodyMesh->SetMassOverrideInKg(NAME_None, 1.100f, true); // Overrides the default huge autocalculated mass (keeps physics stable)
    BodyMesh->SetLinearDamping(1.8f);
    BodyMesh->SetAngularDamping(2.4f);
    BodyMesh->SetVisibility(false, false); // Do NOT propagate to children (keeps visual decks/legs visible!)
    BodyMesh->SetHiddenInGame(true, false); // Do NOT propagate to children (keeps visual decks/legs visible!)
    SetRootComponent(BodyMesh);

    // --- Visible stacked chassis deck (non-physical) ---
    ChassisDeckLower = CreateDefaultSubobject<UStaticMeshComponent>(TEXT("ChassisDeckLower"));
    ChassisDeckLower->SetStaticMesh(CubeMesh);
    ChassisDeckLower->SetWorldScale3D(FVector(0.22f, 0.16f, 0.012f));
    ChassisDeckLower->SetRelativeLocation(FVector(0.f, 0.f, 3.0f));
    ChassisDeckLower->SetupAttachment(BodyMesh);
    ChassisDeckLower->SetSimulatePhysics(false);
    ChassisDeckLower->SetCollisionEnabled(ECollisionEnabled::NoCollision);

    ChassisDeckUpper = CreateDefaultSubobject<UStaticMeshComponent>(TEXT("ChassisDeckUpper"));
    ChassisDeckUpper->SetStaticMesh(CubeMesh);
    ChassisDeckUpper->SetWorldScale3D(FVector(0.22f, 0.16f, 0.010f));
    ChassisDeckUpper->SetRelativeLocation(FVector(0.f, 0.f, 7.0f));
    ChassisDeckUpper->SetupAttachment(BodyMesh);
    ChassisDeckUpper->SetSimulatePhysics(false);
    ChassisDeckUpper->SetCollisionEnabled(ECollisionEnabled::NoCollision);

    ChassisNose = CreateDefaultSubobject<UStaticMeshComponent>(TEXT("ChassisNose"));
    ChassisNose->SetStaticMesh(CubeMesh);
    ChassisNose->SetWorldScale3D(FVector(0.024f, 0.048f, 0.024f));
    ChassisNose->SetRelativeLocation(FVector(9.3f, 0.f, 6.0f));
    ChassisNose->SetupAttachment(BodyMesh);
    ChassisNose->SetSimulatePhysics(false);
    ChassisNose->SetCollisionEnabled(ECollisionEnabled::NoCollision);

    // Leg mounts and links of the Freenove Big Hexapod, as every engine's twin
    // (embodiment_legacy HEX_MOUNTS, HEX_LINKS; pinned by
    // scripts/qa/test_simulator_content.py): legs 0-2 left (front, mid, rear),
    // 3-5 right, the mounts on the chassis mid-plane.
    const FVector LegAttach[6] = {
        FVector( 7.6f,  5.5f, 0.f), FVector( 0.f,  8.5f, 0.f), FVector(-7.6f,  5.5f, 0.f),
        FVector( 7.6f, -5.5f, 0.f), FVector( 0.f, -8.5f, 0.f), FVector(-7.6f, -5.5f, 0.f),
    };

    const float JointLengths[UNmHexapodComponent::JointsPerLeg] = {3.3f, 9.0f, 11.0f}; // cm
    const float JointRadii[UNmHexapodComponent::JointsPerLeg] = {1.7f, 1.5f, 1.3f}; // cm
    const char* JointNames[] = {"coxa", "femur", "tibia"};

    for (int32 leg = 0; leg < UNmHexapodComponent::NumLegs; ++leg)
    {
        FVector PrevOffset = LegAttach[leg];

        for (int32 j = 0; j < UNmHexapodComponent::JointsPerLeg; ++j)
        {
            const FString MeshName  = FString::Printf(TEXT("Leg%d_%s"), leg, ANSI_TO_TCHAR(JointNames[j]));
            const FString JointName = FString::Printf(TEXT("LegJoint%d_%s"), leg, ANSI_TO_TCHAR(JointNames[j]));

            UStaticMeshComponent* Seg = CreateDefaultSubobject<UStaticMeshComponent>(*MeshName);
            Seg->SetStaticMesh(CylinderMesh);
            Seg->SetWorldScale3D(FVector(JointRadii[j] / 50.0f, JointRadii[j] / 50.0f, JointLengths[j] / 100.0f));
            Seg->SetupAttachment(BodyMesh);
            const FVector SegOffset = PrevOffset + FVector(0.f, 0.f, -JointLengths[j] * 0.5f);
            Seg->SetRelativeLocation(SegOffset);
            Seg->SetSimulatePhysics(true);
            Seg->SetMassOverrideInKg(NAME_None, (j == 0) ? 0.070f : ((j == 1) ? 0.075f : 0.025f), true); // Freenove link masses (HEX_LINK_MASS: coxa 70 g, femur 75 g, tibia 25 g)
            Seg->SetLinearDamping(1.0f);
            Seg->SetAngularDamping(1.6f);
            LegSegments.Add(Seg);

            UPhysicsConstraintComponent* Joint = CreateDefaultSubobject<UPhysicsConstraintComponent>(*JointName);
            Joint->SetupAttachment(BodyMesh);
            Joint->SetRelativeLocation(PrevOffset);
            Joint->SetAngularSwing1Limit(EAngularConstraintMotion::ACM_Limited, 75.f);
            Joint->SetAngularSwing2Limit(EAngularConstraintMotion::ACM_Limited, 55.f);
            Joint->SetAngularTwistLimit(EAngularConstraintMotion::ACM_Limited, 45.f);
            Joint->SetLinearXLimit(ELinearConstraintMotion::LCM_Locked, 0.f);
            Joint->SetLinearYLimit(ELinearConstraintMotion::LCM_Locked, 0.f);
            Joint->SetLinearZLimit(ELinearConstraintMotion::LCM_Locked, 0.f);
            Joint->SetAngularDriveMode(EAngularDriveMode::TwistAndSwing);
            Joint->SetAngularOrientationDrive(true, true);
            Joint->SetAngularDriveAccelerationMode(true);
            Joint->SetAngularDriveParams(350.f, 35.f, 1200000.f);
            Joint->SetDisableCollision(true);
            LegJoints.Add(Joint);

            PrevOffset = SegOffset + FVector(0.f, 0.f, -JointLengths[j] * 0.5f);
        }

        // Foot sphere (rigidly attached to tibia segment, ensuring physical and contact integrity)
        UStaticMeshComponent* TibiaSeg = LegSegments[leg * UNmHexapodComponent::JointsPerLeg + 2];
        UStaticMeshComponent* Foot = CreateDefaultSubobject<UStaticMeshComponent>(
            *FString::Printf(TEXT("Foot%d"), leg));
        Foot->SetStaticMesh(SphereMesh);
        Foot->SetWorldScale3D(FVector(0.045f));
        Foot->SetupAttachment(TibiaSeg);
        Foot->SetRelativeLocation(FVector(0.f, 0.f, -JointLengths[2] * 0.5f)); // Rigidly fixed at tibia tip
        Foot->SetSimulatePhysics(false); // Attached subobject inherits parent physics and collision
        Foot->SetCollisionEnabled(ECollisionEnabled::QueryAndPhysics);
        Foot->OnComponentHit.AddDynamic(this, &ANmHexapodActor::OnFootHit);
        FootSpheres.Add(Foot);
    }

    // --- Head camera mount ---
    USceneCaptureComponent2D* HeadCam = CreateDefaultSubobject<USceneCaptureComponent2D>(
        TEXT("HeadCamera"));
    HeadCam->SetupAttachment(BodyMesh);
    HeadCam->SetRelativeLocation(FVector(10.0f, 0.f, 8.5f)); // HEX_HEAD camera
    HeadCam->CaptureSource = ESceneCaptureSource::SCS_FinalColorLDR;
    HeadCam->bCaptureEveryFrame = true;

    // --- Visible sensor package (positioned in BeginPlay; kinematic, follows body) ---
    // Camera housing.
    CameraHousing = CreateDefaultSubobject<UStaticMeshComponent>(TEXT("CameraHousing"));
    CameraHousing->SetStaticMesh(CubeMesh);
    CameraHousing->SetWorldScale3D(FVector(0.05f, 0.09f, 0.06f));
    CameraHousing->SetupAttachment(BodyMesh);
    CameraHousing->SetSimulatePhysics(false);
    CameraHousing->SetCollisionEnabled(ECollisionEnabled::NoCollision);

    // Two ultrasonic "eyes".
    SonarLeft = CreateDefaultSubobject<UStaticMeshComponent>(TEXT("SonarLeft"));
    SonarLeft->SetStaticMesh(SphereMesh);
    SonarLeft->SetWorldScale3D(FVector(0.05f));
    SonarLeft->SetupAttachment(BodyMesh);
    SonarLeft->SetSimulatePhysics(false);
    SonarLeft->SetCollisionEnabled(ECollisionEnabled::NoCollision);

    SonarRight = CreateDefaultSubobject<UStaticMeshComponent>(TEXT("SonarRight"));
    SonarRight->SetStaticMesh(SphereMesh);
    SonarRight->SetWorldScale3D(FVector(0.05f));
    SonarRight->SetupAttachment(BodyMesh);
    SonarRight->SetSimulatePhysics(false);
    SonarRight->SetCollisionEnabled(ECollisionEnabled::NoCollision);

    // --- 4 Brass standoffs connecting the chassis decks ---
    const FVector StandoffOffsets[4] = {
        FVector(  9.5f,  6.0f, 4.5f),
        FVector(  9.5f, -6.0f, 4.5f),
        FVector( -9.5f,  6.0f, 4.5f),
        FVector( -9.5f, -6.0f, 4.5f)
    };
    for (int32 i = 0; i < 4; ++i)
    {
        const FString Name = FString::Printf(TEXT("Standoff_%d"), i);
        UStaticMeshComponent* Standoff = CreateDefaultSubobject<UStaticMeshComponent>(*Name);
        Standoff->SetStaticMesh(CylinderMesh);
        Standoff->SetWorldScale3D(FVector(0.4f / 50.f, 0.4f / 50.f, 5.0f / 100.f));
        Standoff->SetupAttachment(BodyMesh);
        Standoff->SetRelativeLocation(StandoffOffsets[i]);
        Standoff->SetSimulatePhysics(false);
        Standoffs.Add(Standoff);
    }

    // --- 4 Orange/red cosmetic wire runs ---
    struct FWireSpec {
        FVector Loc;
        FRotator Rot;
        float Len;
    };
    FWireSpec WireSpecs[4] = {
        { FVector(0.f,  7.0f, 4.5f), FRotator(0.f, 0.f, 90.f), 20.0f }, // Left wire (longitudinal)
        { FVector(0.f, -7.0f, 4.5f), FRotator(0.f, 0.f, 90.f), 20.0f }, // Right wire (longitudinal)
        { FVector( 7.0f, 0.f, 4.5f), FRotator(90.f, 0.f, 0.f), 13.0f }, // Front cross wire
        { FVector(-7.0f, 0.f, 4.5f), FRotator(90.f, 0.f, 0.f), 13.0f }  // Rear cross wire
    };
    for (int32 i = 0; i < 4; ++i)
    {
        const FString Name = FString::Printf(TEXT("WireRun_%d"), i);
        UStaticMeshComponent* Wire = CreateDefaultSubobject<UStaticMeshComponent>(*Name);
        Wire->SetStaticMesh(CylinderMesh);
        Wire->SetWorldScale3D(FVector(0.2f / 50.f, 0.2f / 50.f, WireSpecs[i].Len / 100.f));
        Wire->SetupAttachment(BodyMesh);
        Wire->SetRelativeLocation(WireSpecs[i].Loc);
        Wire->SetRelativeRotation(WireSpecs[i].Rot);
        Wire->SetSimulatePhysics(false);
        WireRuns.Add(Wire);
    }

    // --- Brain component ---
    HexapodComponent = CreateDefaultSubobject<UNmHexapodComponent>(TEXT("HexapodComponent"));
    HexapodComponent->BodyMesh    = BodyMesh;
    HexapodComponent->LegSegments = LegSegments;
    HexapodComponent->FootSpheres = FootSpheres;
    HexapodComponent->LegJoints   = LegJoints;
    HexapodComponent->HeadCamera  = HeadCam;
}

void ANmHexapodActor::BeginPlay()
{
    // Force absolute dimensions, mass overrides, and proper subobject attachments
    // at BeginPlay to guarantee they completely bypass/override any stale Blueprint serialization data.
    if (BodyMesh)
    {
        BodyMesh->SetMassOverrideInKg(NAME_None, 1.100f, true);
        BodyMesh->SetSimulatePhysics(true);
        BodyMesh->SetVisibility(false, false); // Do NOT propagate to children (keeps visual decks/legs visible!)
        BodyMesh->SetHiddenInGame(true, false); // Do NOT propagate to children (keeps visual decks/legs visible!)
    }

    FVector RootScale = BodyMesh ? BodyMesh->GetRelativeScale3D() : FVector(0.17f, 0.14f, 0.056f);
    if (RootScale.X < 0.001f) RootScale.X = 0.17f;
    if (RootScale.Y < 0.001f) RootScale.Y = 0.14f;
    if (RootScale.Z < 0.001f) RootScale.Z = 0.056f;

    if (BodyMesh && ChassisDeckLower)
    {
        ChassisDeckLower->AttachToComponent(BodyMesh, FAttachmentTransformRules::KeepRelativeTransform);
        ChassisDeckLower->SetRelativeLocation(FVector(0.f, 0.f, 3.0f));
        ChassisDeckLower->SetRelativeScale3D(FVector(0.22f, 0.16f, 0.012f) / RootScale);
        ChassisDeckLower->SetSimulatePhysics(false);
        ChassisDeckLower->SetCollisionEnabled(ECollisionEnabled::NoCollision);
    }

    if (BodyMesh && ChassisDeckUpper)
    {
        ChassisDeckUpper->AttachToComponent(BodyMesh, FAttachmentTransformRules::KeepRelativeTransform);
        ChassisDeckUpper->SetRelativeLocation(FVector(0.f, 0.f, 7.0f));
        ChassisDeckUpper->SetRelativeScale3D(FVector(0.22f, 0.16f, 0.010f) / RootScale);
        ChassisDeckUpper->SetSimulatePhysics(false);
        ChassisDeckUpper->SetCollisionEnabled(ECollisionEnabled::NoCollision);
    }

    if (BodyMesh && ChassisNose)
    {
        ChassisNose->AttachToComponent(BodyMesh, FAttachmentTransformRules::KeepRelativeTransform);
        ChassisNose->SetRelativeLocation(FVector(9.3f, 0.f, 6.0f));
        ChassisNose->SetRelativeScale3D(FVector(0.024f, 0.048f, 0.024f) / RootScale);
        ChassisNose->SetSimulatePhysics(false);
        ChassisNose->SetCollisionEnabled(ECollisionEnabled::NoCollision);
    }

    const FVector StandoffOffsets[4] = {
        FVector(  9.5f,  6.0f, 4.5f),
        FVector(  9.5f, -6.0f, 4.5f),
        FVector( -9.5f,  6.0f, 4.5f),
        FVector( -9.5f, -6.0f, 4.5f)
    };
    for (int32 i = 0; i < Standoffs.Num(); ++i)
    {
        if (BodyMesh && Standoffs[i])
        {
            Standoffs[i]->AttachToComponent(BodyMesh, FAttachmentTransformRules::KeepRelativeTransform);
            Standoffs[i]->SetRelativeLocation(StandoffOffsets[i]);
            Standoffs[i]->SetRelativeScale3D(FVector(0.4f / 50.f, 0.4f / 50.f, 5.0f / 100.f) / RootScale);
            Standoffs[i]->SetSimulatePhysics(false);
            Standoffs[i]->SetCollisionEnabled(ECollisionEnabled::NoCollision);
        }
    }

    struct FWireSpec {
        FVector Loc;
        FRotator Rot;
        float Len;
    };
    FWireSpec WireSpecs[4] = {
        { FVector(0.f,  7.0f, 4.5f), FRotator(0.f, 0.f, 90.f), 20.0f },
        { FVector(0.f, -7.0f, 4.5f), FRotator(0.f, 0.f, 90.f), 20.0f },
        { FVector( 7.0f, 0.f, 4.5f), FRotator(90.f, 0.f, 0.f), 13.0f },
        { FVector(-7.0f, 0.f, 4.5f), FRotator(90.f, 0.f, 0.f), 13.0f }
    };
    for (int32 i = 0; i < WireRuns.Num(); ++i)
    {
        if (BodyMesh && WireRuns[i])
        {
            WireRuns[i]->AttachToComponent(BodyMesh, FAttachmentTransformRules::KeepRelativeTransform);
            WireRuns[i]->SetRelativeLocation(WireSpecs[i].Loc);
            WireRuns[i]->SetRelativeRotation(WireSpecs[i].Rot);
            WireRuns[i]->SetRelativeScale3D(FVector(0.2f / 50.f, 0.2f / 50.f, WireSpecs[i].Len / 100.f) / RootScale);
            WireRuns[i]->SetSimulatePhysics(false);
            WireRuns[i]->SetCollisionEnabled(ECollisionEnabled::NoCollision);
        }
    }

    for (int32 leg = 0; leg < UNmHexapodComponent::NumLegs; ++leg)
    {
        for (int32 j = 0; j < UNmHexapodComponent::JointsPerLeg; ++j)
        {
            const int32 Idx = leg * UNmHexapodComponent::JointsPerLeg + j;
            if (LegSegments.IsValidIndex(Idx) && LegSegments[Idx])
            {
                LegSegments[Idx]->SetSimulatePhysics(true);
                LegSegments[Idx]->SetMassOverrideInKg(NAME_None, (j == 0) ? 0.070f : ((j == 1) ? 0.075f : 0.025f), true);
            }
        }

        // Force rigid non-simulating foot attachment with complete scale safety
        const int32 TibiaIdx = leg * UNmHexapodComponent::JointsPerLeg + 2;
        if (LegSegments.IsValidIndex(TibiaIdx) && LegSegments[TibiaIdx] && FootSpheres.IsValidIndex(leg) && FootSpheres[leg])
        {
            UStaticMeshComponent* TibiaSeg = LegSegments[TibiaIdx];
            UStaticMeshComponent* Foot = FootSpheres[leg];
            Foot->SetSimulatePhysics(false);
            Foot->AttachToComponent(TibiaSeg, FAttachmentTransformRules::KeepRelativeTransform);
            Foot->SetRelativeLocation(FVector(0.f, 0.f, -11.0f * 0.5f)); // Fixed at tibia tip (HEX_LINKS tibia)
            
            FVector TibiaScale = TibiaSeg->GetRelativeScale3D();
            if (TibiaScale.X < 0.001f) TibiaScale.X = 1.0f;
            if (TibiaScale.Y < 0.001f) TibiaScale.Y = 1.0f;
            if (TibiaScale.Z < 0.001f) TibiaScale.Z = 1.0f;
            
            Foot->SetRelativeScale3D(FVector(0.045f) / TibiaScale);
            Foot->SetCollisionEnabled(ECollisionEnabled::QueryAndPhysics);
        }
    }

    Super::BeginPlay();

    const FVector Base  = GetActorLocation();
    const FVector Fwd   = GetActorForwardVector();
    const FVector Right = GetActorRightVector();
    const FVector Up    = GetActorUpVector();

    const FVector BodyHalf =
        (BodyMesh ? BodyMesh->GetComponentScale() : FVector(0.9f, 0.3f, 0.6f)) * 50.f;

    const float AlongX[3] = { BodyHalf.X * 0.6f, 0.f, -BodyHalf.X * 0.6f };
    for (int32 leg = 0; leg < UNmHexapodComponent::NumLegs; ++leg)
    {
        const float Side = (leg < 3) ? 1.f : -1.f;
        const int32 Col  = leg % 3;
        const float ForeBias = (Col == 0) ? 0.55f : (Col == 2 ? -0.55f : 0.0f);
        const FVector Attach = Base
            + Fwd   * AlongX[Col]
            + Right * (Side * BodyHalf.Y * 1.05f)
            - Up    * (BodyHalf.Z * 0.15f);

        const FVector SegDir[3] = {
            (Right * Side * 1.1f + Fwd * ForeBias * 0.6f).GetSafeNormal(),
            (Right * Side * 0.7f + Fwd * ForeBias * 0.35f - Up * 1.05f).GetSafeNormal(),
            (Fwd * ForeBias * 0.20f - Up).GetSafeNormal(),
        };

        FVector Pos = Attach;
        for (int32 j = 0; j < UNmHexapodComponent::JointsPerLeg; ++j)
        {
            const int32 Idx = leg * UNmHexapodComponent::JointsPerLeg + j;
            if (!LegSegments.IsValidIndex(Idx) || !LegSegments[Idx])
            {
                continue;
            }
            UStaticMeshComponent* Seg = LegSegments[Idx];
            const float Len = FMath::Max(Seg->GetComponentScale().Z * 100.f, 4.f);
            const FVector Dir = SegDir[j];
            Seg->SetWorldRotation(FRotationMatrix::MakeFromZ(Dir).Rotator());
            Seg->SetWorldLocation(Pos + Dir * (Len * 0.5f));
            Pos += Dir * Len;
        }
        // Attached foot follows its parent tibia segment automatically in splayed pose
    }

    // Sensor package on the body front: camera housing above the HC-SR04's two
    // forward transducers (HEX_HEAD sonar: 10.5 cm forward, 1.3 cm either side,
    // 6 cm up), where CollectSensors traces from.
    const FVector Front = Base + Fwd * (BodyHalf.X + 3.0f) + Up * (BodyHalf.Z * 0.5f);
    if (CameraHousing) { CameraHousing->SetWorldLocation(Front); }
    if (SonarLeft)     { SonarLeft->SetWorldLocation(Base + Fwd * 10.5f + Right * (-1.3f) + Up * 6.0f); }
    if (SonarRight)    { SonarRight->SetWorldLocation(Base + Fwd * 10.5f + Right * ( 1.3f) + Up * 6.0f); }

    // Wire each leg joint at the world midpoint of the two bodies it connects.
    for (int32 leg = 0; leg < UNmHexapodComponent::NumLegs; ++leg)
    {
        for (int32 j = 0; j < UNmHexapodComponent::JointsPerLeg; ++j)
        {
            const int32 Idx = leg * UNmHexapodComponent::JointsPerLeg + j;
            if (!LegJoints.IsValidIndex(Idx) || !LegSegments.IsValidIndex(Idx))
            {
                continue;
            }
            UStaticMeshComponent* Parent = (j == 0) ? ToRawPtr(BodyMesh) : ToRawPtr(LegSegments[Idx - 1]);
            UStaticMeshComponent* Child  = ToRawPtr(LegSegments[Idx]);
            if (Parent && Child)
            {
                LegJoints[Idx]->SetWorldLocation(
                    0.5f * (Parent->GetComponentLocation() + Child->GetComponentLocation()));
                LegJoints[Idx]->OverrideComponent1 = Parent;
                LegJoints[Idx]->OverrideComponent2 = Child;
                LegJoints[Idx]->InitComponentConstraint();
                LegJoints[Idx]->SetAngularDriveMode(EAngularDriveMode::TwistAndSwing);
                LegJoints[Idx]->SetAngularOrientationDrive(true, true);
                LegJoints[Idx]->SetAngularDriveAccelerationMode(true);
                LegJoints[Idx]->SetAngularDriveParams(350.f, 35.f, 1200000.f);
            }
        }
    }
}

void ANmHexapodActor::OnFootHit(UPrimitiveComponent* HitComp, AActor* /*OtherActor*/,
                                 UPrimitiveComponent* /*OtherComp*/, FVector /*NormalImpulse*/,
                                 const FHitResult& /*Hit*/)
{
    for (int32 f = 0; f < FootSpheres.Num(); ++f)
    {
        if (FootSpheres[f] == HitComp)
        {
            HexapodComponent->FootContacts[f] = true;
            break;
        }
    }
}
