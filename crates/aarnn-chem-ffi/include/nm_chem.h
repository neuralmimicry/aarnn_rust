/* SPDX-FileCopyrightText: masterkiga
 * SPDX-License-Identifier: MIT */
/* C ABI of aarnn-chem (crates/aarnn-chem-ffi). Keep in step with src/lib.rs;
 * the crate's tests check that every exported function is declared here.
 *
 * Handles are registry ids. Buffers are caller-owned for one call. Functions
 * return a negative value on error (-1: see nm_chem_error, -2: internal
 * panic). Units are SI: m, s, mol m^-3, Hz; contact solutes in mol/L.
 *
 * Link the shared library (libaarnn_chem_ffi). It exports only the functions
 * below; a static one would replace some of the C library's maths functions
 * in the host program. */
#pragma once
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif
#define NM_CHEM_ABI_VERSION 1u
#define NM_CHEM_EMITTER_WIDTH 5u /* species index, x, y, z, rate (mol/s) */
uint32_t nm_chem_version(void);
int32_t nm_chem_error(uint8_t* output, uint32_t capacity);
/* World from a WorldSpec JSON; tiles (1,1,1) with halo 0 = whole grid. */
int32_t nm_chem_world_open(const uint8_t* spec_json, uint32_t len, uint32_t tiles_x, uint32_t tiles_y, uint32_t tiles_z, uint32_t halo, uint64_t* output_handle);
int32_t nm_chem_world_close(uint64_t handle);
/* Returns the number of emitters outside the simulated fluid. */
int32_t nm_chem_world_step(uint64_t handle, double dt_s, const double* wind, const double* emitters, uint32_t emitter_count, uint32_t* substeps);
/* count x species doubles; NaN outside the fluid. Returns points inside. */
int32_t nm_chem_world_sample(uint64_t handle, const double* points, uint32_t count, double* output, uint32_t capacity);
int32_t nm_chem_world_species(uint64_t handle, const uint8_t* id, uint32_t len);
int32_t nm_chem_world_connected(uint64_t handle, const double* a, const double* b);
int32_t nm_chem_world_hash(uint64_t handle, uint64_t* output);
/* Amount of each species in the simulated cells, mol. */
int32_t nm_chem_world_amount(uint64_t handle, double* output, uint32_t capacity);
int32_t nm_chem_world_info(uint64_t handle, uint8_t* output, uint32_t capacity);
int32_t nm_chem_species_resolve(const uint8_t* id, uint32_t len, double t_k, double p_pa, double* diffusivity, double* molar_mass);
double nm_chem_water_saturation_pa(double t_k);
/* Saturated vapour, mol m^-3. 0: written; 1: no sourced vapour pressure. */
int32_t nm_chem_saturated_vapour(const uint8_t* id, uint32_t len, double t_k, double* output);
/* JSON (SI): ambient air, one fly's emissions, saturated patches. */
int32_t nm_chem_fly_sources(double t_k, double p_pa, uint8_t* output, uint32_t capacity);
/* Fly receptor bank; door_dir (len 0: none) adds the DoOR-derived ORNs. */
int32_t nm_chem_bank_open_fly(const uint8_t* door_dir, uint32_t len, double t_k, double p_pa, uint64_t* output_handle);
int32_t nm_chem_bank_close(uint64_t handle);
int32_t nm_chem_bank_class(uint64_t handle, const uint8_t* id, uint32_t len);
int32_t nm_chem_bank_report(uint64_t handle, uint8_t* output, uint32_t capacity);
int32_t nm_chem_bank_bind(uint64_t bank_handle, uint64_t world_handle);
/* 0: evoked rate known; 1: no source (keep the spontaneous rate).
 * state: 2 doubles per neuron, zero-initialised, kept by the caller. */
int32_t nm_chem_receptor_air(uint64_t bank_handle, int32_t class_index, double* state, const double* sample, uint32_t species_count, double dt_s, double* evoked);
int32_t nm_chem_receptor_contact(uint64_t bank_handle, int32_t class_index, double* state, const uint8_t* names, uint32_t len, const double* conc_mol_l, uint32_t count, double dt_s, double* evoked);
#ifdef __cplusplus
}
#endif
